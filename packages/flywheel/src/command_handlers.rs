//! Option B `agent_command` handlers (`flywheel.status`, `flywheel.control`, `flywheel.health.run`).
//!
//! Reuses [`crate::control`] and [`crate::health`] with zero duplication, verifies server-stamped
//! `StoreEvent` `cmd.owner` provenance + active Store Owner / non-revoked human authorization
//! (rejecting peer `agent:*` mutations with `E_APPROVAL_REQUIRED`), and enforces
//! `DoorClass::OneWay` + `op` + `params_sha256` human approval pinning on destructive/privileged
//! actions (`reset_breaker`, `kick_train` with `override_culprit_rev`, bulk `unpark_all`).

use crate::control::{
    apply_train_follow_up, handle_control_rpc, load_effective_merge_state,
    load_effective_promote_state, load_ledger_park_snapshots, ControlAction,
    ControlError, ControlFollowUp, ControlReq, TrainLane, POLICY_TASK_DISPATCH_PAUSE_ID,
    UNPARK_ALL_ONE_WAY_THRESHOLD,
};
use crate::health::{query_health_status, run_health_suites, HealthRunReq};
use crate::promote_train::{
    plan_deduped_lead_alert, PromoteTrain, STATE_MERGE_TRAIN_KEY, STATE_PROMOTE_TRAIN_KEY,
};
use crate::pure_store::node_is_revoked;
use crate::triage::{
    binding_node_id, build_triage_receipt, cancel_open_flywheel_decisions_for_target,
    executor_is_external, handle_triage_rpc_ext, is_local_store_executor, load_all_bindings,
    load_binding_node, reconcile_health_run_report, TriageAction, TriageMutationOpts, TriageReq,
    TriageRpcError, TriageRpcInput, TriageRpcOutput, TriageState, DEFAULT_DECISION_SNOOZE_MS,
    EDGE_KIND_RESOLVES, EVENT_DECISION_ANSWERED, EVENT_DECISION_APPLIED, EVENT_DECISION_RESOLVED,
    MAX_FLYWHEEL_SNOOZE_HORIZON_MS, TAG_DECISION_V1, TAG_INBOX,
};
use crate::FlywheelConfig;
use impromptu_core::state::{
    AfterCommitContext, AfterCommitHandler, AfterCommitRegistry, AgentCommandError,
    AgentCommandNode, AgentCommandResult, CommandContext, CommandHandler, CommandHandlerRegistry,
    E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::RefFut;
use impromptu_core::state::{resolve_store_members_caller_auth, store_members_is_populated};
use impromptu_core::state::{
    format_state_node_id, is_human_principal, is_store_principal, resolve_command_backend,
    sha256_hex_json, verify_one_way_approval_backend, Caller, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, EventFilter, EventQuery, Handle, Node, OneWayApproval,
    Precondition, StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};

pub const OP_FLYWHEEL_STATUS: &str = "flywheel.status";
pub const OP_FLYWHEEL_CONTROL: &str = "flywheel.control";
pub const OP_FLYWHEEL_HEALTH_RUN: &str = "flywheel.health.run";
pub const OP_FLYWHEEL_TRIAGE: &str = "flywheel.triage";
pub const HANDLER_FLYWHEEL_DECISION_ACTUATOR: &str = "flywheel.decision_actuator";

const DEFAULT_DISPATCH_PAUSE_KEY: &str = "swarm.task_dispatch.pause";

/// Host runtime dependencies supplied to `flywheel.*` [`CommandHandler`]s.
#[derive(Clone)]
pub struct FlywheelCommandRuntime {
    pub config: Arc<RwLock<FlywheelConfig>>,
    pub promote_train: Option<PromoteTrain>,
}

impl FlywheelCommandRuntime {
    pub fn new(config: FlywheelConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            promote_train: None,
        }
    }

    pub fn with_shared_config(config: Arc<RwLock<FlywheelConfig>>) -> Self {
        Self {
            config,
            promote_train: None,
        }
    }

    pub fn with_promote_train(mut self, train: PromoteTrain) -> Self {
        self.promote_train = Some(train);
        self
    }

    pub fn config_snapshot(&self) -> FlywheelConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg)
}

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg)
}

fn parse_params_object(params: &Value) -> Result<&Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_target_events_bounded(
    store: &dyn StoreBackend,
    target_id: &str,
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
                    targets: vec![target_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_approval(format!("command provenance lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_approval(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

fn verify_active_human_owner(store: &dyn StoreBackend, principal: &str) -> Result<(), AgentCommandError> {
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
        return Err(err_approval(format!("human principal '{p}' is disabled/revoked")));
    }
    let has_members = store_members_is_populated(store)
        .map_err(|e| err_approval(format!("roster lookup failed: {e}")))?;
    if let Some(auth) = resolve_store_members_caller_auth(store, p)
        .map_err(|e| err_approval(format!("owner authorization failed: {e}")))?
    {
        let ok = auth.privilege == CommitPrivilege::Owner
            && auth.provenance == Some(CommitProvenance::Directive);
        if !ok {
            return Err(err_approval(format!(
                "human principal '{p}' is not an active Store Owner"
            )));
        }
        return Ok(());
    }
    if has_members
        || p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
        || !actor_node.is_some_and(|n| n.has_tag("role:owner"))
    {
        return Err(err_approval(format!(
            "human principal '{p}' is not an active Store Owner"
        )));
    }
    Ok(())
}

/// Loads `ctx.command_id`, verifies server-stamped `StoreEvent` provenance for `cmd.owner`,
/// and normalizes `cmd.version` to the verified pre-claim version so post-claim `CommandExecutor`
/// runs validate inline human-owned `OneWay` commands and detect claim-time tampering.
fn load_and_verify_command(ctx: &CommandContext) -> Result<AgentCommandNode, AgentCommandError> {
    let ctx_store = resolve_command_backend(&ctx.store);
    let node = ctx_store
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| err_approval(format!("command '{}' not found", ctx.command_id)))?;
    let mut cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;
    let owner = cmd.owner.trim().to_string();
    if owner.is_empty() {
        return Err(err_approval(format!("command '{}' has empty owner", cmd.id)));
    }
    if let Some(actor_node) = ctx_store
        .node_get(&owner)
        .map_err(|e| err_approval(format!("owner lookup failed: {e}")))?
        .filter(|n| !n.deleted)
    {
        if node_is_revoked(&actor_node) {
            return Err(err_approval(format!(
                "command owner '{owner}' is disabled/revoked"
            )));
        }
    }

    let events = query_target_events_bounded(ctx_store.as_ref(), &cmd.id)?;
    let mut mutating: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| {
            is_mutating_node_event(ev)
                && ev
                    .payload
                    .get("version")
                    .and_then(Value::as_u64)
                    .is_none_or(|v| v <= cmd.version)
        })
        .collect();
    if mutating.is_empty() {
        return Err(err_approval(format!(
            "command '{}' lacks server-stamped commit provenance",
            cmd.id
        )));
    }
    mutating.sort_by_key(|ev| {
        (
            ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0),
            ev.seq,
        )
    });

    let put_events: Vec<&StoreEvent> = mutating
        .iter()
        .copied()
        .filter(|ev| ev.kind == StoreEventKind::NodePut.as_str())
        .collect();
    let Some(create_ev) = put_events.first().copied() else {
        return Err(err_approval(format!(
            "command '{}' lacks NodePut creation event",
            cmd.id
        )));
    };
    if create_ev.actor != owner
        || create_ev.payload.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err(err_approval(format!(
            "command '{}' creation event actor does not match owner '{owner}'",
            cmd.id
        )));
    }

    let mut pre_claim_version = 1u64;
    let mut pre_claim_pinned: Option<(Value, Value, Value, Value)> = None;
    for ev in &put_events {
        let ver = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0);
        let body = ev.payload.get("body").unwrap_or(&Value::Null);
        let has_claimed_by = body
            .get("claimed_by")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_claimed_by {
            pre_claim_version = pre_claim_version.max(ver);
            pre_claim_pinned = Some((
                body.get("op").cloned().unwrap_or(Value::Null),
                body.get("door").cloned().unwrap_or(Value::Null),
                body.get("params").cloned().unwrap_or(Value::Null),
                body.get("approval").cloned().unwrap_or(Value::Null),
            ));
        }
    }

    let executor_actor = ctx.agent_principal.trim();
    for ev in &mutating {
        let ver = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0);
        if ver <= pre_claim_version {
            if is_human_principal(&owner) {
                if ev.actor != owner {
                    return Err(err_approval(format!(
                        "human command '{}' was mutated by non-owner actor before claim",
                        cmd.id
                    )));
                }
            } else if ev.actor != owner && !is_human_principal(&ev.actor) {
                return Err(err_approval(format!(
                    "command '{}' was mutated by third-party agent before claim",
                    cmd.id
                )));
            }
        } else {
            if ev.actor != executor_actor {
                return Err(err_approval(format!(
                    "command '{}' was mutated by non-executor actor '{}' during execution",
                    cmd.id, ev.actor
                )));
            }
            if ev.kind == StoreEventKind::NodePut.as_str() {
                let body = ev.payload.get("body").unwrap_or(&Value::Null);
                let pinned = (
                    body.get("op").cloned().unwrap_or(Value::Null),
                    body.get("door").cloned().unwrap_or(Value::Null),
                    body.get("params").cloned().unwrap_or(Value::Null),
                    body.get("approval").cloned().unwrap_or(Value::Null),
                );
                if pre_claim_pinned.as_ref() != Some(&pinned) {
                    return Err(err_approval(format!(
                        "command '{}' executor altered pinned command fields during claim/run",
                        cmd.id
                    )));
                }
            } else if ev.kind == StoreEventKind::NodeTagsAdded.as_str()
                || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
            {
                let key = if ev.kind == StoreEventKind::NodeTagsAdded.as_str() {
                    "added"
                } else {
                    "removed"
                };
                if let Some(arr) = ev.payload.get(key).and_then(Value::as_array) {
                    if arr
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|t| !t.starts_with("status:"))
                    {
                        return Err(err_approval(format!(
                            "command '{}' executor altered non-status tags during claim/run",
                            cmd.id
                        )));
                    }
                }
            } else {
                return Err(err_approval(format!(
                    "command '{}' unexpected event kind '{}' during claim/run",
                    cmd.id, ev.kind
                )));
            }
        }
    }

    cmd.version = pre_claim_version;
    Ok(cmd)
}

/// Verifies `DoorClass::OneWay` human approval (`verify_one_way_approval_backend`) PLUS mandatory `op`
/// and `params_sha256` pinning on any referenced Store `approval:*`/`inbox:*` node, as well as
/// active Store Owner status for `approved_by`.
fn verify_pinned_one_way_approval(
    ctx: &CommandContext,
    cmd: &AgentCommandNode,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let ctx_store = resolve_command_backend(&ctx.store);
    if ctx.door != DoorClass::OneWay || cmd.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' op '{}' requires door='one_way'",
            cmd.id, ctx.op
        )));
    }
    verify_one_way_approval_backend(ctx_store.as_ref(), cmd, ctx.now_ms)?;
    let appr = cmd
        .approval
        .as_ref()
        .ok_or_else(|| err_approval("missing verified human approval"))?;
    verify_active_human_owner(ctx_store.as_ref(), &appr.approved_by)?;

    let raw_ref = appr.approval_ref.trim();
    let lookup_id = raw_ref.strip_prefix("node:").unwrap_or(raw_ref);
    let ref_is_store_node = raw_ref.starts_with("inbox:")
        || raw_ref.starts_with("approval:")
        || raw_ref.starts_with("node:");
    if let Some(anode) = ctx_store
        .node_get(lookup_id)
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?
    {
        let op_pinned = anode
            .body
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if op_pinned != Some(ctx.op.as_str()) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' must pin op '{}'",
                ctx.op
            )));
        }
        let expected_sha = sha256_hex_json(params);
        let psha = anode
            .body
            .get("params_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err_approval(format!(
                    "approval node '{lookup_id}' missing mandatory params_sha256 pin"
                ))
            })?;
        if !psha.eq_ignore_ascii_case(&expected_sha) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' params_sha256 mismatch"
            )));
        }
    } else if ref_is_store_node || !is_human_principal(&cmd.owner) {
        return Err(err_approval(format!(
            "missing required Store approval node '{lookup_id}'"
        )));
    }
    Ok(appr.approved_by.trim().to_string())
}

fn verify_human_or_one_way_caller(
    ctx: &CommandContext,
    cmd: &AgentCommandNode,
    params: &Value,
    require_one_way: bool,
) -> Result<Caller, AgentCommandError> {
    let ctx_store = resolve_command_backend(&ctx.store);
    let principal = if require_one_way || ctx.door == DoorClass::OneWay {
        verify_pinned_one_way_approval(ctx, cmd, params)?
    } else {
        if !is_human_principal(&cmd.owner) {
            return Err(err_approval(format!(
                "command '{}' op '{}' requires a human:* owner or verified one_way approval (got '{}')",
                cmd.id, ctx.op, cmd.owner
            )));
        }
        verify_active_human_owner(ctx_store.as_ref(), &cmd.owner)?;
        cmd.owner.trim().to_string()
    };
    Caller::from_external(&principal).map_err(err_approval)
}

fn sanitize_transport_params(params: &Value) -> Result<Map<String, Value>, AgentCommandError> {
    let mut obj = parse_params_object(params)?.clone();
    obj.remove("caller_principal");
    obj.remove("store_path");
    obj.remove("http_envelope");
    obj.remove("store_id");
    obj.remove("store");
    Ok(obj)
}

fn map_control_err(err: ControlError) -> AgentCommandError {
    match &err {
        ControlError::PermissionDenied(m) => err_approval(m.clone()),
        ControlError::InvalidParams { .. } => err_invalid(err.to_string()),
        ControlError::NotFound(_) | ControlError::Conflict { .. } | ControlError::Internal(_) => {
            AgentCommandError::new(E_HANDLER_FAILED, err.to_string())
                .with_details(err.to_json_body())
        }
    }
}

fn read_dispatch_pause_summary(store: &dyn StoreBackend) -> Result<Value, String> {
    if let Some(node) = store
        .node_get(POLICY_TASK_DISPATCH_PAUSE_ID)?
        .filter(|n| !n.deleted)
    {
        return Ok(json!({
            "state_id": node.id,
            "paused": node.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
            "reason": node.body.get("reason").cloned().unwrap_or(Value::Null),
            "updated_by": node.body.get("updated_by").cloned().unwrap_or(Value::Null),
            "updated_at_ms": node.body.get("updated_at_ms").cloned().unwrap_or(Value::Null),
            "version": node.version,
        }));
    }
    for owner in [impromptu_core::state::STORE_PRINCIPAL] {
        if let Ok(lid) = format_state_node_id(owner, DEFAULT_DISPATCH_PAUSE_KEY) {
            if let Some(node) = store.node_get(&lid)?.filter(|n| !n.deleted) {
                return Ok(json!({
                    "state_id": node.id,
                    "paused": node.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
                    "reason": node.body.get("reason").cloned().unwrap_or(Value::Null),
                    "updated_by": node.body.get("updated_by").cloned().unwrap_or(Value::Null),
                    "updated_at_ms": node.body.get("updated_at_ms").cloned().unwrap_or(Value::Null),
                    "version": node.version,
                }));
            }
        }
    }
    Ok(json!({
        "state_id": POLICY_TASK_DISPATCH_PAUSE_ID,
        "paused": false,
        "reason": null,
        "version": 0,
    }))
}

/// `flywheel.status` (`DoorClass::Read`).
///
/// Queries live health suite status, dispatch pause policy, merge/promote train state, and triage
/// binding counts directly from Store without touching legacy HTTP endpoints.
pub struct FlywheelStatusHandler {
    runtime: Arc<FlywheelCommandRuntime>,
}

impl CommandHandler for FlywheelStatusHandler {
    fn op(&self) -> &str {
        OP_FLYWHEEL_STATUS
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
            let ctx_store = resolve_command_backend(&ctx.store);
            let _ = parse_params_object(&params)?;
            let cmd = load_and_verify_command(ctx)?;
            if is_human_principal(&cmd.owner) {
                verify_active_human_owner(ctx_store.as_ref(), &cmd.owner)?;
            } else if cmd.owner.trim() != ctx.agent_principal.trim() {
                return Err(err_approval(format!(
                    "peer agent '{}' is not authorized to invoke {}",
                    cmd.owner, OP_FLYWHEEL_STATUS
                )));
            }

            let cfg = self.runtime.config_snapshot();
            let store = ctx_store.clone();
            let now_ms = ctx.now_ms;
            tokio::task::spawn_blocking(move || {
                let s = store.as_ref();
                let train_owner = impromptu_core::state::STORE_PRINCIPAL;
                let health = query_health_status(s, &cfg, now_ms).map_err(err_failed)?;
                let dispatch_pause = read_dispatch_pause_summary(s).map_err(err_failed)?;
                let merge_id = format_state_node_id(train_owner, STATE_MERGE_TRAIN_KEY)
                    .map_err(err_failed)?;
                let (merge_state, merge_ver) =
                    load_effective_merge_state(s, &merge_id).map_err(map_control_err)?;
                let promote_id = format_state_node_id(train_owner, STATE_PROMOTE_TRAIN_KEY)
                    .map_err(err_failed)?;
                let (promote_state, promote_ver) =
                    load_effective_promote_state(s, &promote_id).map_err(map_control_err)?;

                let bindings = load_all_bindings(s).map_err(err_failed)?;
                let (mut pending, mut accepted, mut rejected, mut deferred, mut resolved) =
                    (0usize, 0usize, 0usize, 0usize, 0usize);
                let mut by_source: std::collections::BTreeMap<String, [usize; 5]> =
                    std::collections::BTreeMap::new();
                for (_node, b) in &bindings {
                    let bucket = by_source.entry(b.source_name.clone()).or_default();
                    let status = crate::triage::effective_triage_status(b, now_ms).0;
                    if status == "resolved" {
                        resolved += 1;
                        bucket[4] += 1;
                    } else {
                        match b.triage_state {
                            TriageState::Pending { .. } => {
                                pending += 1;
                                bucket[0] += 1;
                            }
                            TriageState::Accepted { .. } => {
                                accepted += 1;
                                bucket[1] += 1;
                            }
                            TriageState::Rejected { .. } => {
                                rejected += 1;
                                bucket[2] += 1;
                            }
                            TriageState::Deferred { .. } => {
                                deferred += 1;
                                bucket[3] += 1;
                            }
                        }
                    }
                }
                let mut source_counts = Map::new();
                for (src, [p, a, r, d, res]) in by_source {
                    source_counts.insert(
                        src,
                        json!({
                            "pending": p,
                            "accepted": a,
                            "rejected": r,
                            "deferred": d,
                            "resolved": res,
                            "total": p + a + r + d + res,
                        }),
                    );
                }

                Ok(json!({
                    "ok": true,
                    "enabled": cfg.enabled,
                    "sources": cfg.resolved_sources(),
                    "supported_source_kinds": crate::config::SUPPORTED_SOURCE_KINDS,
                    "source_counts": source_counts,
                    "health": health,
                    "dispatch_pause": dispatch_pause,
                    "merge_train": {
                        "state_id": merge_id,
                        "version": merge_ver,
                        "state": merge_state,
                    },
                    "promote_train": {
                        "state_id": promote_id,
                        "version": promote_ver,
                        "state": promote_state,
                    },
                    "triage_counts": {
                        "pending": pending,
                        "accepted": accepted,
                        "rejected": rejected,
                        "deferred": deferred,
                        "resolved": resolved,
                        "total": bindings.len(),
                    },
                }))
            })
            .await
            .map_err(|e| err_failed(format!("flywheel.status worker failed: {e}")))?
        })
    }
}

/// `flywheel.control` (`DoorClass::TwoWay`, elevating to `DoorClass::OneWay` with `op` +
/// `params_sha256` human approval pinning on `reset_breaker`, `kick_train` with
/// `override_culprit_rev`, and bulk `unpark_all` above `UNPARK_ALL_ONE_WAY_THRESHOLD`).
pub struct FlywheelControlHandler {
    runtime: Arc<FlywheelCommandRuntime>,
}

impl CommandHandler for FlywheelControlHandler {
    fn op(&self) -> &str {
        OP_FLYWHEEL_CONTROL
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
            let cmd = load_and_verify_command(ctx)?;
            let mut sanitized = sanitize_transport_params(&params)?;
            if !sanitized.contains_key("client_op_id") {
                if let Some(ref cid) = ctx.client_op_id {
                    sanitized.insert("client_op_id".into(), Value::String(cid.clone()));
                }
            }
            let mut req: ControlReq = serde_json::from_value(Value::Object(sanitized))
                .map_err(|e| err_invalid(format!("invalid flywheel.control params: {e}")))?;

            let unique_task_ids: BTreeSet<&str> = req
                .task_ids
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let requires_one_way = matches!(req.action, ControlAction::ResetBreaker)
                || (req.action == ControlAction::KickTrain && req.override_culprit_rev.is_some())
                || (req.action == ControlAction::UnparkAll
                    && unique_task_ids.len() > UNPARK_ALL_ONE_WAY_THRESHOLD);

            let caller = verify_human_or_one_way_caller(ctx, &cmd, &params, requires_one_way)?;
            if requires_one_way {
                req.confirmed = true;
            }
            let cfg = self.runtime.config_snapshot();
            let store = ctx_store.clone();
            let cfg_for_ctrl = cfg.clone();
            let caller_for_ctrl = caller.clone();

            let ctrl_action = req.action;
            let ctrl_lane = req.lane;
            let ctrl_now_ms = ctx_store.now_ms().max(ctx.now_ms);
            let (resp, follow_up) = tokio::task::spawn_blocking(move || {
                let ledger = load_ledger_park_snapshots(store.as_ref());
                let out = handle_control_rpc(
                    store.as_ref(),
                    &caller_for_ctrl,
                    false,
                    &cfg_for_ctrl,
                    &req,
                    &ledger,
                )
                .map_err(map_control_err)?;
                match ctrl_action {
                    ControlAction::ResumeTrain => {
                        let lane = ctrl_lane.unwrap_or(TrainLane::Both);
                        if lane.includes_submit() {
                            let _ = cancel_open_flywheel_decisions_for_target(
                                store.as_ref(),
                                &caller_for_ctrl,
                                "lane:submit",
                                "lane stop cleared",
                                ctrl_now_ms,
                            );
                        }
                        if lane.includes_promote() {
                            let _ = cancel_open_flywheel_decisions_for_target(
                                store.as_ref(),
                                &caller_for_ctrl,
                                "lane:promote",
                                "lane stop cleared",
                                ctrl_now_ms,
                            );
                        }
                    }
                    ControlAction::ResetBreaker => {
                        let _ = cancel_open_flywheel_decisions_for_target(
                            store.as_ref(),
                            &caller_for_ctrl,
                            "lane:dispatch:breaker",
                            "lane stop cleared",
                            ctrl_now_ms,
                        );
                    }
                    _ => {}
                }
                Ok(out)
            })
            .await
            .map_err(|e| err_failed(format!("flywheel.control worker failed: {e}")))??;

            if let Some(ref train) = self.runtime.promote_train {
                if follow_up.wake_submit || follow_up.wake_promote || follow_up.clear_submit_cooldowns {
                    apply_train_follow_up(train, &follow_up);
                }
            }
            if let Some(ref suite_id) = follow_up.recheck_suite_id {
                let has_suite = cfg.health.enabled
                    && cfg
                        .health
                        .suites
                        .iter()
                        .any(|s| s.enabled && s.id == *suite_id);
                if has_suite {
                    let hreq = HealthRunReq {
                        suite_id: Some(suite_id.clone()),
                        force: true,
                        ..Default::default()
                    };
                    let now_ms = ctx_store.now_ms().max(ctx.now_ms);
                    if let Ok(mut report) =
                        run_health_suites(Arc::clone(&ctx_store), &caller, &cfg, &hreq, now_ms).await
                    {
                        let _ = reconcile_health_run_report(
                            ctx_store.as_ref(),
                            &caller,
                            &cfg,
                            Some(suite_id.as_str()),
                            now_ms,
                            &mut report,
                        );
                    }
                }
            }

            serde_json::to_value(resp).map_err(|e| err_failed(format!("encode control resp: {e}")))
        })
    }
}

/// `flywheel.health.run` (`DoorClass::TwoWay`).
///
/// Runs matching `[flywheel.health.suites]`, enforces monotonic ratchets, updates durable
/// `flywheel_health_snapshot` nodes, and reconciles fingerprinted health findings.
pub struct FlywheelHealthRunHandler {
    runtime: Arc<FlywheelCommandRuntime>,
}

impl CommandHandler for FlywheelHealthRunHandler {
    fn op(&self) -> &str {
        OP_FLYWHEEL_HEALTH_RUN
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
            let cmd = load_and_verify_command(ctx)?;
            let caller = verify_human_or_one_way_caller(ctx, &cmd, &params, false)?;
            let mut sanitized = sanitize_transport_params(&params)?;
            if let Some(Value::String(s)) = sanitized.get_mut("suite_id") {
                let trimmed = s.trim().to_string();
                if trimmed.is_empty() {
                    sanitized.remove("suite_id");
                } else {
                    *s = trimmed;
                }
            }
            let mut req: HealthRunReq = serde_json::from_value(Value::Object(sanitized))
                .map_err(|e| err_invalid(format!("invalid flywheel.health.run params: {e}")))?;
            req.store_path = None;

            let cfg = self.runtime.config_snapshot();
            let now_ms = ctx_store.now_ms().max(ctx.now_ms);
            let mut report = run_health_suites(Arc::clone(&ctx_store), &caller, &cfg, &req, now_ms)
                .await
                .map_err(err_failed)?;
            if let Err(err) = reconcile_health_run_report(
                ctx_store.as_ref(),
                &caller,
                &cfg,
                req.suite_id.as_deref(),
                now_ms,
                &mut report,
            ) {
                eprintln!("[flywheel] health binding reconciliation failed: {err}");
            }
            let mut out = serde_json::to_value(&report)
                .map_err(|e| err_failed(format!("encode health run report: {e}")))?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("ok".into(), Value::Bool(true));
            }
            Ok(out)
        })
    }
}

fn map_triage_err(err: TriageRpcError) -> AgentCommandError {
    match err {
        TriageRpcError::PermissionDenied(m) => err_approval(m),
        TriageRpcError::InvalidParams(m) => err_invalid(m),
        TriageRpcError::Conflict(m) => AgentCommandError::new(E_HANDLER_FAILED, m.clone())
            .with_details(json!({ "status": 409, "code": "conflict", "error": m })),
        TriageRpcError::NotFound(m) => AgentCommandError::new(E_HANDLER_FAILED, m.clone())
            .with_details(json!({ "status": 404, "code": "not_found", "error": m })),
        TriageRpcError::Internal(m) => err_failed(m),
    }
}

/// `flywheel.triage` (`DoorClass::TwoWay`, elevating to `DoorClass::OneWay` with `op` +
/// `params_sha256` human approval pinning for external-executor `accept` or active
/// external-executor `reject`).
pub struct FlywheelTriageHandler {
    runtime: Arc<FlywheelCommandRuntime>,
}

impl CommandHandler for FlywheelTriageHandler {
    fn op(&self) -> &str {
        OP_FLYWHEEL_TRIAGE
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
            let cmd = load_and_verify_command(ctx)?;
            let mut sanitized = sanitize_transport_params(&params)?;
            if !sanitized.contains_key("client_op_id") {
                if let Some(ref cid) = ctx.client_op_id {
                    sanitized.insert("client_op_id".into(), Value::String(cid.clone()));
                }
            }
            if !sanitized.contains_key("binding_id") {
                if let Some(target_ref) = sanitized.remove("target_ref") {
                    sanitized.insert("binding_id".into(), target_ref);
                }
            }
            if !sanitized.contains_key("until_ms") {
                if let Some(snooze) = sanitized.remove("snoozed_until_ms") {
                    sanitized.insert("until_ms".into(), snooze);
                }
            }
            let input: TriageRpcInput = serde_json::from_value(Value::Object(sanitized))
                .map_err(|e| err_invalid(format!("invalid flywheel.triage params: {e}")))?;
            if input.base.action == TriageAction::List {
                return Err(err_invalid(
                    "flywheel.triage supports accept, defer, reject, or reopen (use flywheel.status for reads)",
                ));
            }
            let cfg = self.runtime.config_snapshot();
            let resolved_bid = input
                .base
                .binding_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let src = input.base.source_name.as_deref()?.trim();
                    let item = input.base.source_item_id.as_deref()?.trim();
                    (!src.is_empty() && !item.is_empty()).then(|| binding_node_id(src, item))
                });
            let existing_binding = match resolved_bid.as_deref() {
                Some(bid) => load_binding_node(ctx_store.as_ref(), bid)
                    .map_err(err_failed)?
                    .map(|(_, b)| b),
                None => None,
            };
            let requires_one_way = match input.base.action {
                TriageAction::Accept => {
                    let eff_exec = input.base.executor.as_deref().or_else(|| {
                        existing_binding
                            .as_ref()
                            .and_then(|b| b.executor_name.as_deref())
                    });
                    executor_requires_one_way(&cfg, eff_exec)
                }
                TriageAction::Reject => existing_binding.as_ref().is_some_and(|b| {
                    b.execution_id.is_some()
                        && executor_requires_one_way(&cfg, b.executor_name.as_deref())
                }),
                _ => false,
            };
            let caller = verify_human_or_one_way_caller(ctx, &cmd, &params, requires_one_way)?;
            let action = input.base.action;
            let op_id = input.client_op_id.clone();
            let opts = TriageMutationOpts {
                priority: input.priority,
                expected_version: input.expected_version,
                note: input.note,
                client_op_id: input.client_op_id,
            };
            let req = input.base;
            let store = ctx_store.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                handle_triage_rpc_ext(store.as_ref(), &caller, false, &cfg, &req, &opts)
                    .map_err(map_triage_err)
            })
            .await
            .map_err(|e| err_failed(format!("flywheel.triage worker failed: {e}")))??;
            let receipt = build_triage_receipt(&outcome, action, op_id.as_deref());
            let out = TriageRpcOutput {
                base: outcome.resp,
                receipt: Some(receipt),
                ui_payload: None,
            };
            serde_json::to_value(out).map_err(|e| err_failed(format!("encode triage resp: {e}")))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlywheelDecisionScope {
    Triage,
    Health,
    Lane,
}

impl FlywheelDecisionScope {
    fn from_decision_id(id: &str) -> Option<Self> {
        if id.starts_with("inbox_decision_fw_triage_") {
            Some(Self::Triage)
        } else if id.starts_with("inbox_decision_fw_health_") {
            Some(Self::Health)
        } else if id.starts_with("inbox_decision_fw_lane_") {
            Some(Self::Lane)
        } else {
            None
        }
    }
}

/// Result of running [`actuate_flywheel_decision`] on an `inbox_decision_fw_*` decision node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlywheelDecisionActuation {
    /// Already resolved/closed, not a flywheel decision, or skipped fail-closed on provenance.
    NoOp,
    /// Freeform `other_direction`: decision stayed `answered` and `role:lead` was alerted.
    OtherDirectionAlerted { alert_id: String, newly_emitted: bool },
    /// External executor / `one_way` option lacked a matching `OneWayApproval`; stayed `answered`.
    BlockedApproval { reason: String },
    /// Option actuated and decision advanced `answered -> resolved` (`decision.applied`).
    Applied { option_id: String, resolves_target: Option<String> },
}

fn payload_is_untrusted(payload: &Value) -> bool {
    match payload.get("provenance") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => {
            CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData)
                == CommitProvenance::UntrustedData
        }
        Some(_) => true,
    }
}

fn opt_trimmed(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn decision_actuator_op_id(decision_id: &str, version: u64, suffix: &str) -> String {
    let digest = sha256_hex_json(&json!([
        HANDLER_FLYWHEEL_DECISION_ACTUATOR,
        decision_id,
        version,
        suffix,
    ]));
    format!("fwdec:{suffix}:{}:{version}", &digest[..24])
}

fn option_door_is_one_way(body: &Value, option_id: &str) -> bool {
    body.pointer("/decision_packet/options")
        .or_else(|| body.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|opt| {
            opt_trimmed(opt.get("id")) == Some(option_id)
                && opt_trimmed(opt.get("door"))
                    .is_some_and(|d| d.eq_ignore_ascii_case("one_way"))
        })
}

/// Fails closed for any configured `external` executor AND any unconfigured non-local executor
/// (e.g. when `FlywheelConfig` is default/absent).
fn executor_requires_one_way(config: &FlywheelConfig, exec_id: Option<&str>) -> bool {
    executor_is_external(config, exec_id) || !is_local_store_executor(Some(config), exec_id)
}

fn is_external_store_origin_tags(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| t.trim().eq_ignore_ascii_case("origin:external_store"))
}

struct DecisionApprovalCheck<'a> {
    store: &'a dyn StoreBackend,
    dec: &'a Node,
    event_actor: Option<&'a str>,
    event_payload: &'a Value,
    answered_by: &'a str,
    expected_op: &'a str,
    expected_params: &'a Value,
    now_ms: i64,
}

fn verify_decision_one_way_approval(chk: DecisionApprovalCheck<'_>) -> Result<(), String> {
    let DecisionApprovalCheck {
        store,
        dec,
        event_actor,
        event_payload,
        answered_by,
        expected_op,
        expected_params,
        now_ms,
    } = chk;
    let event_matches_answerer = event_actor
        .map(str::trim)
        .is_some_and(|a| is_human_principal(a) && a.eq_ignore_ascii_case(answered_by));
    let raw = dec
        .body
        .get("approval")
        .filter(|v| !v.is_null())
        .or_else(|| dec.body.pointer("/response/approval").filter(|v| !v.is_null()))
        .or_else(|| {
            event_matches_answerer
                .then(|| event_payload.get("approval").filter(|v| !v.is_null()))
                .flatten()
        })
        .ok_or_else(|| {
            format!(
                "decision '{}' requires OneWayApproval before dispatching a one_way action",
                dec.id
            )
        })?;
    let approval: OneWayApproval = serde_json::from_value(raw.clone())
        .map_err(|e| format!("invalid OneWayApproval on decision '{}': {e}", dec.id))?;
    let raw_ref = approval.approval_ref.trim();
    if raw_ref.is_empty() || raw_ref.chars().any(char::is_control) {
        return Err(format!(
            "OneWayApproval on decision '{}' has invalid approval_ref",
            dec.id
        ));
    }
    let approved_by = approval.approved_by.trim();
    if !is_human_principal(approved_by) || !approved_by.eq_ignore_ascii_case(answered_by) {
        return Err(format!(
            "OneWayApproval approved_by '{approved_by}' does not match answered_by '{answered_by}'"
        ));
    }
    verify_active_human_owner(store, approved_by).map_err(|e| e.message)?;

    let ref_is_store_node = raw_ref.starts_with("inbox:")
        || raw_ref.starts_with("approval:")
        || raw_ref.starts_with("node:");
    let lookup_id = raw_ref.strip_prefix("node:").unwrap_or(raw_ref);
    if lookup_id == dec.id {
        return Err(format!(
            "OneWayApproval on decision '{}' cannot self-reference '{lookup_id}'",
            dec.id
        ));
    }
    let Some(anode) = store
        .node_get(lookup_id)
        .map_err(|e| format!("approval node lookup failed: {e}"))?
    else {
        if ref_is_store_node
            || !is_human_principal(&dec.owner)
            || !dec.owner.trim().eq_ignore_ascii_case(approved_by)
        {
            return Err(format!(
                "missing required Store approval node '{lookup_id}' for decision '{}'",
                dec.id
            ));
        }
        return Ok(());
    };
    if anode.deleted {
        return Err(format!("approval node '{lookup_id}' is deleted"));
    }
    if is_external_store_origin_tags(&anode.tags) {
        return Err(format!(
            "approval node '{lookup_id}' carries 'origin:external_store' and cannot authorize a one_way action"
        ));
    }
    for bad_tag in [
        "status:rejected",
        "status:denied",
        "status:cancelled",
        "status:expired",
        "status:pending",
    ] {
        if anode.has_tag(bad_tag) {
            return Err(format!("approval node '{lookup_id}' is '{bad_tag}'"));
        }
    }
    let verdict = anode
        .body
        .get("verdict")
        .or_else(|| anode.body.get("decision"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(ref v) = verdict {
        if matches!(
            v.as_str(),
            "deny" | "denied" | "reject" | "rejected" | "cancel" | "cancelled"
        ) {
            return Err(format!(
                "approval node '{lookup_id}' has negative verdict '{v}'"
            ));
        }
    }
    let is_approval_node = anode.has_tag("approval") && anode.has_tag("status:approved");
    let has_positive_verdict = verdict
        .as_deref()
        .is_some_and(|v| matches!(v, "approve" | "approved" | "allow" | "allowed"));
    let is_resolved_inbox =
        anode.has_tag("inbox") && anode.has_tag("status:resolved") && has_positive_verdict;
    if !is_approval_node && !is_resolved_inbox {
        return Err(format!(
            "approval node '{lookup_id}' lacks positive approval tags/verdict"
        ));
    }
    if is_approval_node {
        if !anode.owner.trim().eq_ignore_ascii_case(approved_by) {
            return Err(format!(
                "approval node '{lookup_id}' owner '{}' does not match approved_by '{approved_by}'",
                anode.owner.trim()
            ));
        }
    } else if !is_human_principal(&anode.owner) && !anode.has_tag("inbox") {
        return Err(format!(
            "approval node '{lookup_id}' must be human-owned or an inbox node"
        ));
    }
    let target = opt_trimmed(anode.body.get("decision_id"))
        .or_else(|| opt_trimmed(anode.body.get("command_id")))
        .or_else(|| opt_trimmed(anode.body.get("cmd_id")))
        .ok_or_else(|| {
            format!("approval node '{lookup_id}' is missing mandatory decision_id/command_id")
        })?;
    if target != dec.id {
        return Err(format!(
            "approval node '{lookup_id}' targets '{target}', not '{}'",
            dec.id
        ));
    }
    if opt_trimmed(anode.body.get("op")) != Some(expected_op) {
        return Err(format!(
            "approval node '{lookup_id}' must pin op '{expected_op}'"
        ));
    }
    if let Some(exp_val) = anode.body.get("expires_at_ms").filter(|v| !v.is_null()) {
        let exp_ms = exp_val
            .as_i64()
            .ok_or_else(|| format!("approval node '{lookup_id}' has non-integer expires_at_ms"))?;
        if exp_ms <= now_ms {
            return Err(format!(
                "approval node '{lookup_id}' expired ({exp_ms} <= {now_ms})"
            ));
        }
    }
    if let Some(psha_val) = anode.body.get("params_sha256").filter(|v| !v.is_null()) {
        let psha = psha_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("approval node '{lookup_id}' has invalid params_sha256"))?;
        let expected_sha = sha256_hex_json(expected_params);
        if !psha.eq_ignore_ascii_case(&expected_sha) {
            return Err(format!("approval node '{lookup_id}' params_sha256 mismatch"));
        }
    }
    let events = query_target_events_bounded(store, lookup_id).map_err(|e| e.message)?;
    let mutating: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| is_mutating_node_event(ev))
        .collect();
    let Some(last_human_seq) = mutating
        .iter()
        .filter(|ev| ev.actor.eq_ignore_ascii_case(approved_by))
        .map(|ev| ev.seq)
        .max()
    else {
        return Err(format!(
            "approval node '{lookup_id}' has no server-stamped event authored by '{approved_by}'"
        ));
    };
    if is_approval_node && mutating.iter().any(|ev| !ev.actor.eq_ignore_ascii_case(approved_by)) {
        return Err(format!(
            "approval node '{lookup_id}' has unexpected/tampered mutation event"
        ));
    }
    if mutating
        .iter()
        .any(|ev| ev.seq > last_human_seq && !ev.actor.eq_ignore_ascii_case(approved_by))
    {
        return Err(format!(
            "approval node '{lookup_id}' was mutated after '{approved_by}' approval"
        ));
    }
    Ok(())
}

fn parse_snooze_ms(v: &Value) -> Result<i64, String> {
    v.as_i64()
        .ok_or_else(|| "decision snoozed_until_ms must be an i64 epoch-ms integer".to_string())
}

fn resolve_decision_snooze_until(
    dec: &Node,
    event_payload: &Value,
    now_ms: i64,
) -> Result<i64, String> {
    let fresh = [
        dec.body.pointer("/response/snoozed_until_ms"),
        dec.body.pointer("/response/until_ms"),
        event_payload.get("snoozed_until_ms"),
        event_payload.get("until_ms"),
    ]
    .into_iter()
    .flatten()
    .find(|v| !v.is_null());
    let ts = if let Some(v) = fresh {
        parse_snooze_ms(v)?
    } else {
        let mut fallback = None;
        for v in [
            dec.body.pointer("/decision_packet/snoozed_until_ms"),
            dec.body.get("snoozed_until_ms"),
        ]
        .into_iter()
        .flatten()
        .filter(|v| !v.is_null())
        {
            let cand = parse_snooze_ms(v)?;
            if cand > now_ms {
                fallback = Some(cand);
                break;
            }
        }
        fallback.unwrap_or_else(|| now_ms.saturating_add(DEFAULT_DECISION_SNOOZE_MS))
    };
    if ts <= 0 {
        return Err(format!("decision snoozed_until_ms must be positive, got {ts}"));
    }
    if now_ms > 0 {
        let max_ts = now_ms.saturating_add(MAX_FLYWHEEL_SNOOZE_HORIZON_MS);
        if ts > max_ts {
            return Err(format!(
                "decision snoozed_until_ms {ts} exceeds maximum 365-day horizon ({max_ts})"
            ));
        }
    }
    Ok(ts)
}

fn lane_control_req(
    action: ControlAction,
    lane: Option<TrainLane>,
    reason: Option<String>,
    client_op_id: String,
    confirmed: bool,
) -> ControlReq {
    ControlReq {
        action,
        task_id: None,
        task_ids: Vec::new(),
        expected_version: None,
        lane,
        override_culprit_rev: None,
        unpark_canary_tasks: false,
        dry_run: None,
        suite_id: None,
        restore: false,
        prev_status: None,
        reason,
        confirmed,
        confirm_token: None,
        client_op_id: Some(client_op_id),
        caller_principal: None,
        store_path: None,
        http_envelope: false,
    }
}

struct PlannedActuatorCommit {
    pre: Vec<Precondition>,
    ops: Vec<CommitOp>,
    op_id: String,
    is_primary: bool,
}

struct ActuationPlan {
    outcome: FlywheelDecisionActuation,
    actor: String,
    commits: Vec<PlannedActuatorCommit>,
    follow_up: Option<ControlFollowUp>,
}

impl ActuationPlan {
    fn immediate(outcome: FlywheelDecisionActuation) -> Self {
        Self {
            outcome,
            actor: String::new(),
            commits: Vec::new(),
            follow_up: None,
        }
    }
}

fn plan_decision_applied(
    store: &dyn StoreBackend,
    dec: &Node,
    actor: &str,
    option_id: &str,
    resolves_target: Option<&str>,
    note: &str,
    now_ms: i64,
) -> Result<PlannedActuatorCommit, String> {
    let status = opt_trimmed(dec.body.get("status")).unwrap_or("responded");
    let mut handles = vec![format!("node:{}", dec.id)];
    if let Some(req_by) = opt_trimmed(dec.body.get("requested_by")) {
        if !handles.iter().any(|h| h == req_by) {
            handles.push(req_by.to_string());
        }
    }
    let mut ops = vec![
        CommitOp::PatchNode {
            id: dec.id.clone(),
            patch: json!({
                "decision_status": "resolved",
                "decision_resolved_at_ms": now_ms,
                "decision_resolved_by": actor,
                "resolution_note": note,
            }),
            actor: actor.to_string(),
        },
        CommitOp::EmitEvent {
            kind: EVENT_DECISION_APPLIED.to_string(),
            actor: actor.to_string(),
            target: dec.id.clone(),
            payload: json!({
                "node_id": dec.id,
                "request_id": dec.id,
                "status": status,
                "prev_decision_status": "answered",
                "decision_status": "resolved",
                "chosen_option_id": option_id,
                "actor": actor,
                "at_ms": now_ms,
                "handles": handles,
            }),
        },
    ];
    if let Some(target_id) = resolves_target {
        let dst = Handle::Node(target_id.to_string());
        if store
            .edge_list_kind(Some(&dec.id), Some(&dst.as_str()), Some(EDGE_KIND_RESOLVES))?
            .is_empty()
        {
            ops.push(CommitOp::PutEdge {
                actor: actor.to_string(),
                src: dec.id.clone(),
                dst,
                kind: Some(EDGE_KIND_RESOLVES.to_string()),
            });
        }
    }
    Ok(PlannedActuatorCommit {
        pre: vec![Precondition::NodeVersion {
            id: dec.id.clone(),
            expected: dec.version,
        }],
        ops,
        op_id: decision_actuator_op_id(&dec.id, dec.version, "apply"),
        is_primary: true,
    })
}

fn actuate_flywheel_decision_inner(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    decision_id: &str,
    event_actor: Option<&str>,
    event_payload: &Value,
    actuator_principal: Option<&str>,
    now_ms: i64,
) -> Result<ActuationPlan, String> {
    let Some(scope) = FlywheelDecisionScope::from_decision_id(decision_id) else {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    };
    if payload_is_untrusted(event_payload) {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    }
    if let Some(actor) = event_actor.map(str::trim) {
        if !is_human_principal(actor) && !is_store_principal(actor) {
            return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
        }
    }
    let Some(dec) = store.node_get(decision_id)?.filter(|n| !n.deleted) else {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    };
    if !dec.tags.iter().any(|t| t == TAG_INBOX)
        || !dec.tags.iter().any(|t| t == TAG_DECISION_V1)
        || is_external_store_origin_tags(&dec.tags)
        || opt_trimmed(dec.body.pointer("/metadata/source")) != Some("flywheel")
    {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    }
    let dec_status = opt_trimmed(dec.body.get("decision_status"))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if dec_status != "answered" {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    }
    let Some(answered_by) = opt_trimmed(dec.body.get("answered_by")) else {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    };
    if let Some(actor) = event_actor.map(str::trim) {
        if is_human_principal(actor) && !actor.eq_ignore_ascii_case(answered_by) {
            return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
        }
    }
    if verify_active_human_owner(store, answered_by).is_err() {
        return Ok(ActuationPlan::immediate(FlywheelDecisionActuation::NoOp));
    }
    let human_caller = Caller::from_external(answered_by)?;
    let commit_actor = match actuator_principal.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => {
            if is_store_principal(p) {
                return Err(format!(
                    "{HANDLER_FLYWHEEL_DECISION_ACTUATOR} refuses reserved principal '{p}'"
                ));
            }
            Caller::from_external(p)?.principal
        }
        None => human_caller.principal.clone(),
    };
    let answer_text = opt_trimmed(dec.body.get("answer_text")).map(str::to_string);
    let target_ref = opt_trimmed(dec.body.get("target_ref")).unwrap_or("").to_string();
    let thread_id = opt_trimmed(dec.body.get("thread_id"))
        .or_else(|| opt_trimmed(dec.body.pointer("/metadata/alert_id")))
        .map(str::to_string);
    let chosen = opt_trimmed(dec.body.get("chosen_option_id"));

    // Freeform `other_direction`: keep `decision_status = "answered"` and wake `role:lead`.
    let Some(option_id) = chosen.filter(|id| *id != "other_direction") else {
        let digest = sha256_hex_json(&json!([
            HANDLER_FLYWHEEL_DECISION_ACTUATOR,
            "other_direction",
            dec.id,
            dec.version,
        ]));
        let alert_id = format!("fw-alert:other-dir:{}", &digest[..16]);
        let note = answer_text
            .as_deref()
            .unwrap_or("(no freeform text supplied)");
        let text = format!(
            "[flywheel] owner gave other_direction on decision {} ({target_ref}): {note} — decision remains answered pending lead action.",
            dec.id
        );
        let planned = plan_deduped_lead_alert(
            store,
            &commit_actor,
            &alert_id,
            "decision_other_direction",
            &text,
            json!({
                "decision_id": dec.id,
                "target_ref": target_ref,
                "thread_id": thread_id,
                "answered_by": answered_by,
                "answer_text": answer_text,
            }),
            now_ms,
        )?;
        let newly_emitted = planned.is_some();
        let commits = planned
            .into_iter()
            .map(|(pre, ops)| PlannedActuatorCommit {
                pre,
                ops,
                op_id: decision_actuator_op_id(&dec.id, dec.version, "otherdir"),
                is_primary: true,
            })
            .collect();
        return Ok(ActuationPlan {
            outcome: FlywheelDecisionActuation::OtherDirectionAlerted {
                alert_id,
                newly_emitted,
            },
            actor: commit_actor,
            commits,
            follow_up: None,
        });
    };

    match scope {
        FlywheelDecisionScope::Triage | FlywheelDecisionScope::Health => {
            let action = match (scope, option_id) {
                (FlywheelDecisionScope::Triage, "accept")
                | (FlywheelDecisionScope::Health, "create_task") => TriageAction::Accept,
                (FlywheelDecisionScope::Triage, "defer")
                | (FlywheelDecisionScope::Health, "snooze") => TriageAction::Defer,
                (FlywheelDecisionScope::Triage, "reject")
                | (FlywheelDecisionScope::Health, "dismiss") => TriageAction::Reject,
                _ => {
                    return Err(format!(
                        "unsupported option '{option_id}' on flywheel decision '{}'",
                        dec.id
                    ));
                }
            };
            let binding_id = opt_trimmed(dec.body.pointer("/metadata/binding_id"))
                .or((!target_ref.is_empty()).then_some(target_ref.as_str()))
                .ok_or_else(|| format!("flywheel decision '{}' missing binding_id", dec.id))?
                .to_string();
            let expected_rev = opt_trimmed(dec.body.pointer("/metadata/revision_fingerprint"))
                .ok_or_else(|| {
                    format!(
                        "flywheel decision '{}' missing metadata.revision_fingerprint",
                        dec.id
                    )
                })?
                .to_string();
            let dst = Handle::Node(binding_id.clone());
            let already_resolved_edge = !store
                .edge_list_kind(Some(&dec.id), Some(&dst.as_str()), Some(EDGE_KIND_RESOLVES))?
                .is_empty();
            if !already_resolved_edge {
                let (bnode, binding) = load_binding_node(store, &binding_id)?
                    .ok_or_else(|| format!("flywheel binding '{binding_id}' not found"))?;
                if binding.revision_fingerprint != expected_rev {
                    return Err(format!(
                        "stale revision_fingerprint for '{binding_id}': decision expected '{expected_rev}', current '{}'",
                        binding.revision_fingerprint
                    ));
                }
                let needs_one_way = match action {
                    TriageAction::Accept => {
                        executor_requires_one_way(config, binding.executor_name.as_deref())
                            || option_door_is_one_way(&dec.body, option_id)
                    }
                    TriageAction::Reject => {
                        binding.execution_id.is_some()
                            && executor_requires_one_way(config, binding.executor_name.as_deref())
                    }
                    _ => false,
                };
                if needs_one_way {
                    let expected_params = json!({
                        "decision_id": dec.id,
                        "option_id": option_id,
                        "target_ref": binding_id,
                        "expected_revision": expected_rev,
                    });
                    if let Err(reason) = verify_decision_one_way_approval(DecisionApprovalCheck {
                        store,
                        dec: &dec,
                        event_actor,
                        event_payload,
                        answered_by,
                        expected_op: OP_FLYWHEEL_TRIAGE,
                        expected_params: &expected_params,
                        now_ms,
                    }) {
                        return Ok(ActuationPlan::immediate(
                            FlywheelDecisionActuation::BlockedApproval { reason },
                        ));
                    }
                }
                let answered_at = dec
                    .body
                    .get("answered_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let until_ms = if action == TriageAction::Defer {
                    Some(resolve_decision_snooze_until(&dec, event_payload, now_ms)?)
                } else {
                    None
                };
                let already_mutated = match (action, &binding.triage_state) {
                    (TriageAction::Accept, st) => st.is_accepted_for(&expected_rev),
                    (
                        TriageAction::Defer,
                        TriageState::Deferred {
                            deferred_by,
                            deferred_at,
                            deferred_revision,
                            ..
                        },
                    ) => {
                        deferred_by.eq_ignore_ascii_case(answered_by)
                            && *deferred_at >= answered_at
                            && deferred_revision.as_deref() == Some(expected_rev.as_str())
                    }
                    (
                        TriageAction::Reject,
                        TriageState::Rejected {
                            rejected_by,
                            rejected_at,
                            rejected_revision,
                            ..
                        },
                    ) => {
                        rejected_by.eq_ignore_ascii_case(answered_by)
                            && *rejected_at >= answered_at
                            && rejected_revision == &expected_rev
                    }
                    _ => false,
                };
                if !already_mutated {
                    let reason = answer_text
                        .clone()
                        .or_else(|| Some(format!("applied decision {} ({option_id})", dec.id)));
                    let req = TriageReq {
                        action,
                        binding_id: Some(binding_id.clone()),
                        source_name: None,
                        source_item_id: None,
                        expected_revision: Some(expected_rev),
                        executor: None,
                        reason,
                        until_ms,
                        status_filter: None,
                        caller_principal: None,
                    };
                    let opts = TriageMutationOpts {
                        priority: None,
                        expected_version: Some(bnode.version),
                        note: Some(format!("decision:{}", dec.id)),
                        client_op_id: Some(decision_actuator_op_id(
                            &dec.id,
                            dec.version,
                            "triage",
                        )),
                    };
                    handle_triage_rpc_ext(store, &human_caller, false, config, &req, &opts)
                        .map_err(|e| e.to_string())?;
                }
            }
            let note = format!("applied flywheel option '{option_id}' to {binding_id}");
            let apply_commit = plan_decision_applied(
                store,
                &dec,
                &commit_actor,
                option_id,
                Some(&binding_id),
                &note,
                now_ms,
            )?;
            Ok(ActuationPlan {
                outcome: FlywheelDecisionActuation::Applied {
                    option_id: option_id.to_string(),
                    resolves_target: Some(binding_id),
                },
                actor: commit_actor,
                commits: vec![apply_commit],
                follow_up: None,
            })
        }
        FlywheelDecisionScope::Lane => {
            let dedup_key = opt_trimmed(dec.body.pointer("/metadata/dedup_key")).map(str::to_string);
            let reason = answer_text
                .clone()
                .unwrap_or_else(|| format!("applied lane decision {} ({option_id})", dec.id));
            let mut follow_up: Option<ControlFollowUp> = None;
            let mut commits: Vec<PlannedActuatorCommit> = Vec::new();
            match option_id {
                "ping_lead" => {
                    let digest = sha256_hex_json(&json!([
                        HANDLER_FLYWHEEL_DECISION_ACTUATOR,
                        "ping_lead",
                        dec.id,
                        dec.version,
                    ]));
                    let alert_id = format!("fw-alert:lane-ping:{}", &digest[..16]);
                    let text = format!(
                        "[flywheel] owner requested lead diagnosis on halted {target_ref} (decision {}): {reason}",
                        dec.id
                    );
                    if let Some((pre, ops)) = plan_deduped_lead_alert(
                        store,
                        &commit_actor,
                        &alert_id,
                        "lane_stop_ping_lead",
                        &text,
                        json!({
                            "decision_id": dec.id,
                            "target_ref": target_ref,
                            "dedup_key": dedup_key,
                            "thread_id": thread_id,
                            "answered_by": answered_by,
                        }),
                        now_ms,
                    )? {
                        commits.push(PlannedActuatorCommit {
                            pre,
                            ops,
                            op_id: decision_actuator_op_id(&dec.id, dec.version, "ping"),
                            is_primary: false,
                        });
                    }
                }
                "retry_lane" => {
                    let ledger = load_ledger_park_snapshots(store);
                    match target_ref.as_str() {
                        "lane:promote" | "lane:submit" => {
                            let lane = if target_ref == "lane:promote" {
                                TrainLane::Promote
                            } else {
                                TrainLane::Submit
                            };
                            let kick_req = lane_control_req(
                                ControlAction::KickTrain,
                                Some(lane),
                                Some(reason.clone()),
                                decision_actuator_op_id(&dec.id, dec.version, "kick"),
                                false,
                            );
                            match handle_control_rpc(
                                store,
                                &human_caller,
                                false,
                                config,
                                &kick_req,
                                &ledger,
                            ) {
                                Ok((_, fu)) => follow_up = Some(fu),
                                Err(ControlError::Conflict {
                                    code: "lane_paused",
                                    ..
                                }) =>
                                {
                                    let resume_req = lane_control_req(
                                        ControlAction::ResumeTrain,
                                        Some(lane),
                                        Some(reason),
                                        decision_actuator_op_id(&dec.id, dec.version, "resume"),
                                        false,
                                    );
                                    handle_control_rpc(
                                        store,
                                        &human_caller,
                                        false,
                                        config,
                                        &resume_req,
                                        &ledger,
                                    )
                                    .map_err(|e| e.to_string())?;
                                    let (_, fu) = handle_control_rpc(
                                        store,
                                        &human_caller,
                                        false,
                                        config,
                                        &kick_req,
                                        &ledger,
                                    )
                                    .map_err(|e| e.to_string())?;
                                    follow_up = Some(fu);
                                }
                                Err(e) => return Err(e.to_string()),
                            }
                        }
                        "lane:dispatch:breaker" => {
                            let expected_params = json!({
                                "decision_id": dec.id,
                                "option_id": option_id,
                                "target_ref": target_ref,
                            });
                            if let Err(why) =
                                verify_decision_one_way_approval(DecisionApprovalCheck {
                                    store,
                                    dec: &dec,
                                    event_actor,
                                    event_payload,
                                    answered_by,
                                    expected_op: OP_FLYWHEEL_CONTROL,
                                    expected_params: &expected_params,
                                    now_ms,
                                })
                            {
                                return Ok(ActuationPlan::immediate(
                                    FlywheelDecisionActuation::BlockedApproval { reason: why },
                                ));
                            }
                            let reset_req = lane_control_req(
                                ControlAction::ResetBreaker,
                                None,
                                Some(reason),
                                decision_actuator_op_id(&dec.id, dec.version, "reset"),
                                true,
                            );
                            let (_, fu) = handle_control_rpc(
                                store,
                                &human_caller,
                                false,
                                config,
                                &reset_req,
                                &ledger,
                            )
                            .map_err(|e| e.to_string())?;
                            follow_up = Some(fu);
                        }
                        other => {
                            return Err(format!(
                                "unsupported lane target_ref '{other}' on decision '{}'",
                                dec.id
                            ));
                        }
                    }
                }
                "keep_paused" => {
                    let ledger = load_ledger_park_snapshots(store);
                    let (action, lane) = match target_ref.as_str() {
                        "lane:promote" => (ControlAction::PauseTrain, Some(TrainLane::Promote)),
                        "lane:submit" => (ControlAction::PauseTrain, Some(TrainLane::Submit)),
                        "lane:dispatch:breaker" => (ControlAction::PauseDispatch, None),
                        other => {
                            return Err(format!(
                                "unsupported lane target_ref '{other}' on decision '{}'",
                                dec.id
                            ));
                        }
                    };
                    let pause_req = lane_control_req(
                        action,
                        lane,
                        Some(reason),
                        decision_actuator_op_id(&dec.id, dec.version, "pause"),
                        false,
                    );
                    let (_, fu) = handle_control_rpc(
                        store,
                        &human_caller,
                        false,
                        config,
                        &pause_req,
                        &ledger,
                    )
                    .map_err(|e| e.to_string())?;
                    follow_up = Some(fu);
                }
                _ => {
                    return Err(format!(
                        "unsupported lane option '{option_id}' on flywheel decision '{}'",
                        dec.id
                    ));
                }
            }
            let note = format!("applied flywheel lane option '{option_id}' on {target_ref}");
            commits.push(plan_decision_applied(
                store,
                &dec,
                &commit_actor,
                option_id,
                None,
                &note,
                now_ms,
            )?);
            Ok(ActuationPlan {
                outcome: FlywheelDecisionActuation::Applied {
                    option_id: option_id.to_string(),
                    resolves_target: None,
                },
                actor: commit_actor,
                commits,
                follow_up,
            })
        }
    }
}

/// Idempotently actuates a human-answered `inbox_decision_fw_{triage,health,lane}_*` canonical
/// decision across all 9 option IDs (plus freeform `other_direction` staying `answered` and waking
/// `role:lead`), emitting `decision.applied` (and `resolves` for `triage`/`health` bindings) as
/// the verified `answered_by` human principal (never the reserved `store` principal).
pub fn actuate_flywheel_decision(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    decision_id: &str,
    event_actor: Option<&str>,
    event_payload: &Value,
    now_ms: i64,
) -> Result<FlywheelDecisionActuation, String> {
    let plan = actuate_flywheel_decision_inner(
        store,
        config,
        decision_id,
        event_actor,
        event_payload,
        None,
        now_ms,
    )?;
    let mut primary_applied = true;
    for c in plan.commits {
        match store.commit_with_meta(
            &plan.actor,
            &c.pre,
            &c.ops,
            &CommitMeta::with_client_op_id(c.op_id),
        ) {
            Ok(_) => {}
            Err(CommitError::PreconditionFailed(_)) => {
                if c.is_primary {
                    primary_applied = false;
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    if !primary_applied {
        return Ok(match plan.outcome {
            FlywheelDecisionActuation::OtherDirectionAlerted { alert_id, .. } => {
                FlywheelDecisionActuation::OtherDirectionAlerted {
                    alert_id,
                    newly_emitted: false,
                }
            }
            _ => FlywheelDecisionActuation::NoOp,
        });
    }
    Ok(plan.outcome)
}

fn event_decision_id(event: &StoreEvent) -> Option<&str> {
    let raw = opt_trimmed(event.payload.get("node_id"))
        .or_else(|| opt_trimmed(event.payload.get("request_id")))
        .unwrap_or_else(|| event.target.trim());
    let bare = raw.strip_prefix("node:").unwrap_or(raw).trim();
    (!bare.is_empty()).then_some(bare)
}

/// Store-driven [`AfterCommitHandler`] closing bidirectional Flywheel <-> Decision actuation on
/// `decision.answered` / `decision.resolved` for `inbox_decision_fw_{triage,health,lane}_*`.
///
/// Commits `decision.applied` transitions and deduplicated `role:lead` alerts via
/// `ctx.backend.commit_with_retry` as `ctx.agent_principal` (never `STORE_PRINCIPAL`). Underlying
/// triage/control RPCs commit as the verified `answered_by` human caller (matching
/// `FlywheelControlHandler` / `FlywheelTriageHandler`, requiring an `Admin`/`Unarmed` HTTP session
/// rather than a `SessionIdentity::Principal`-bound session).
#[derive(Clone)]
pub struct FlywheelDecisionAfterCommitHandler {
    runtime: Arc<FlywheelCommandRuntime>,
}

impl Default for FlywheelDecisionAfterCommitHandler {
    fn default() -> Self {
        Self::new(Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default())))
    }
}

impl FlywheelDecisionAfterCommitHandler {
    pub fn new(runtime: Arc<FlywheelCommandRuntime>) -> Self {
        Self { runtime }
    }
}

impl AfterCommitHandler for FlywheelDecisionAfterCommitHandler {
    fn name(&self) -> &str {
        HANDLER_FLYWHEEL_DECISION_ACTUATOR
    }

    fn handles_event(&self, event: &StoreEvent) -> bool {
        (event.kind == EVENT_DECISION_ANSWERED || event.kind == EVENT_DECISION_RESOLVED)
            && event_decision_id(event)
                .and_then(FlywheelDecisionScope::from_decision_id)
                .is_some()
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() {
                return Ok(());
            }
            let Some(decision_id) = event_decision_id(event).map(str::to_string) else {
                return Ok(());
            };
            let store = resolve_command_backend(ctx.store_backend());
            let cfg = self.runtime.config_snapshot();
            let ev_actor = event.actor.clone();
            let ev_payload = event.payload.clone();
            let now_ms = if ctx.now_ms > 0 {
                ctx.now_ms
            } else {
                store.now_ms()
            };
            let agent_principal = ctx.agent_principal.trim().to_string();
            if agent_principal.is_empty() || is_store_principal(&agent_principal) {
                return Err(format!(
                    "{HANDLER_FLYWHEEL_DECISION_ACTUATOR} requires a non-store agent_principal"
                ));
            }
            let plan = tokio::task::spawn_blocking(move || {
                actuate_flywheel_decision_inner(
                    store.as_ref(),
                    &cfg,
                    &decision_id,
                    Some(&ev_actor),
                    &ev_payload,
                    Some(&agent_principal),
                    now_ms,
                )
            })
            .await
            .map_err(|e| format!("{HANDLER_FLYWHEEL_DECISION_ACTUATOR} worker failed: {e}"))??;
            for c in plan.commits {
                match ctx
                    .backend
                    .commit_with_retry(
                        &c.pre,
                        &c.ops,
                        &CommitMeta::with_client_op_id(c.op_id),
                    )
                    .await
                {
                    Ok(_) | Err(CommitError::PreconditionFailed(_)) => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
            if let (Some(train), Some(fu)) = (&self.runtime.promote_train, plan.follow_up) {
                if fu.wake_submit || fu.wake_promote || fu.clear_submit_cooldowns {
                    apply_train_follow_up(train, &fu);
                }
            }
            Ok(())
        })
    }
}

/// Registers [`FlywheelDecisionAfterCommitHandler`] on `registry` with default config.
pub fn register_flywheel_after_commit(registry: &AfterCommitRegistry) -> Result<(), String> {
    registry.register(Arc::new(FlywheelDecisionAfterCommitHandler::default()))
}

/// Registers [`FlywheelDecisionAfterCommitHandler`] on `registry` sharing `runtime`.
pub fn register_flywheel_after_commit_with_runtime(
    registry: &AfterCommitRegistry,
    runtime: Arc<FlywheelCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(FlywheelDecisionAfterCommitHandler::new(runtime)))
}

/// Registers all `flywheel.*` `CommandHandler`s (`flywheel.status`, `flywheel.control`,
/// `flywheel.health.run`, `flywheel.triage`) on `registry`.
pub fn register_flywheel_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    runtime: Arc<FlywheelCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(FlywheelStatusHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(FlywheelControlHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(FlywheelHealthRunHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(FlywheelTriageHandler { runtime }))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::control::tests::{
        ensure_store_members_table, put_store_member, GuardedNodeReadBackend,
    };
    use crate::promote_train::{MergeTrainState, PromoteTrainState};
    use impromptu_core::state::AgentCommandSpec;
    use impromptu_store::{in_memory_store, CommitMeta, CommitOp, Handle};
    use std::sync::atomic::Ordering;
    use tokio_util::sync::CancellationToken;

    fn seed_status_command(backing: &Store, cmd_id: &str, owner: &str, agent_name: &str) {
        let mut spec = AgentCommandSpec::new(
            cmd_id,
            Handle::Agent(agent_name.to_string()),
            OP_FLYWHEEL_STATUS,
            DoorClass::Read,
        );
        spec.params = json!({});
        backing
            .backend()
            .commit_with_meta(
                owner,
                &[],
                &spec.to_commit_ops(owner).expect("to_commit_ops"),
                &CommitMeta::default(),
            )
            .expect("commit status command");
    }

    fn status_ctx(store: Store, cmd_id: &str, agent_name: &str) -> CommandContext {
        CommandContext {
            store_id: "primary".into(),
            store: Arc::clone(store.backend()),
            agent_id: None,
            agent_name: agent_name.into(),
            agent_principal: format!("agent:{agent_name}"),
            role: Some("worker".into()),
            boot_id: "boot-test".into(),
            command_id: cmd_id.into(),
            op: OP_FLYWHEEL_STATUS.into(),
            door: DoorClass::Read,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn multi_user_flywheel_status_skips_human_state_reads() {
        let backing = in_memory_store();
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: impromptu_store::STORE_PRINCIPAL.into(),
                    body: json!({ "name": "alice" }),
                }],
            )
            .expect("seed owner actor");
        seed_status_command(&backing, "cmd:status-mu", "human:alice", "alice--worker-1");

        let (store, human_reads) = GuardedNodeReadBackend::wrap(&backing, true, &[]);
        let handler = FlywheelStatusHandler {
            runtime: Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default())),
        };

        let summary0 = read_dispatch_pause_summary(store.as_hooked_backend().as_ref()).expect("absent pause summary");
        assert_eq!(summary0["state_id"], POLICY_TASK_DISPATCH_PAUSE_ID);
        assert_eq!(summary0["paused"], false);
        assert_eq!(summary0["version"], 0);

        let out0 = handler
            .execute(&status_ctx(store.clone(), "cmd:status-mu", "alice--worker-1"), json!({}))
            .await
            .expect("flywheel.status absent state");
        assert_eq!(out0["ok"], true);
        assert_eq!(
            out0["merge_train"]["state_id"],
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap()
        );
        assert_eq!(
            out0["promote_train"]["state_id"],
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY)
                .unwrap()
        );
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);

        let store_pause_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY)
                .unwrap();
        let store_merge_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY)
                .unwrap();
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(store_pause_id.clone()),
                        tags: vec!["state".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: json!({ "paused": true, "reason": "store-pause" }),
                    },
                    CommitOp::PutNode {
                        id: Some(store_merge_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: true,
                            next_batch_seq: 5,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(store_promote_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: true,
                            last_promoted_rev: 88,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                ],
            )
            .expect("seed store state nodes");

        let out1 = handler
            .execute(&status_ctx(store.clone(), "cmd:status-mu", "alice--worker-1"), json!({}))
            .await
            .expect("flywheel.status populated state:store:*");
        assert_eq!(out1["dispatch_pause"]["state_id"], store_pause_id);
        assert_eq!(out1["dispatch_pause"]["paused"], true);
        assert_eq!(out1["dispatch_pause"]["reason"], "store-pause");
        assert_eq!(out1["merge_train"]["state_id"], store_merge_id);
        assert_eq!(out1["merge_train"]["state"]["next_batch_seq"], 5);
        assert_eq!(out1["promote_train"]["state_id"], store_promote_id);
        assert_eq!(out1["promote_train"]["state"]["last_promoted_rev"], 88);
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);

        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_TASK_DISPATCH_PAUSE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: impromptu_store::STORE_PRINCIPAL.into(),
                    body: json!({ "paused": false, "reason": "policy-wins" }),
                }],
            )
            .expect("seed policy pause");
        let summary_policy = read_dispatch_pause_summary(store.as_hooked_backend().as_ref()).expect("policy pause summary");
        assert_eq!(summary_policy["state_id"], POLICY_TASK_DISPATCH_PAUSE_ID);
        assert_eq!(summary_policy["paused"], false);
        assert_eq!(summary_policy["reason"], "policy-wins");
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn flywheel_status_and_pause_summary_fail_closed_on_read_errors() {
        let backing = in_memory_store();
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: impromptu_store::STORE_PRINCIPAL.into(),
                    body: json!({ "name": "alice" }),
                }],
            )
            .expect("seed owner actor");
        seed_status_command(&backing, "cmd:status-err", "human:alice", "alice--worker-1");
        seed_status_command(
            &backing,
            "cmd:status-err-self",
            "agent:alice--worker-1",
            "alice--worker-1",
        );

        let handler = FlywheelStatusHandler {
            runtime: Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default())),
        };

        // ADR 0001: store:meta is no longer read for dispatch pause or flywheel.status.
        let (meta_denied, _) = GuardedNodeReadBackend::wrap(&backing, false, &["store:meta"]);
        assert!(read_dispatch_pause_summary(meta_denied.as_hooked_backend().as_ref()).is_ok());

        let (policy_denied, _) =
            GuardedNodeReadBackend::wrap(&backing, true, &[POLICY_TASK_DISPATCH_PAUSE_ID]);
        let err_policy = read_dispatch_pause_summary(policy_denied.as_hooked_backend().as_ref()).unwrap_err();
        assert!(err_policy.contains("E_PERMISSION_DENIED"), "{err_policy}");

        let store_pause_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY)
                .unwrap();
        let (store_pause_denied, _) =
            GuardedNodeReadBackend::wrap(&backing, true, &[&store_pause_id]);
        let err_store_pause = read_dispatch_pause_summary(store_pause_denied.as_hooked_backend().as_ref()).unwrap_err();
        assert!(err_store_pause.contains("E_PERMISSION_DENIED"), "{err_store_pause}");

        let store_merge_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let (store_merge_denied, _) =
            GuardedNodeReadBackend::wrap(&backing, true, &[&store_merge_id]);
        let err_status_merge = handler
            .execute(
                &status_ctx(store_merge_denied, "cmd:status-err", "alice--worker-1"),
                json!({}),
            )
            .await
            .unwrap_err();
        assert_eq!(err_status_merge.code, E_HANDLER_FAILED);
        assert!(
            err_status_merge.message.contains("E_PERMISSION_DENIED"),
            "{err_status_merge:?}"
        );
    }

    #[tokio::test]
    async fn store_members_only_flywheel_status_skips_human_state_and_probes_once() {
        let backing = in_memory_store();
        let owner_pause_id =
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY).unwrap();
        let owner_merge_id =
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let owner_promote_id =
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let store_pause_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY)
                .unwrap();
        let store_merge_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(impromptu_store::STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY)
                .unwrap();

        backing
            .commit_as(
                &Caller::new(DEFAULT_HUMAN_PRINCIPAL),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(owner_pause_id.clone()),
                        tags: vec!["state".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({ "paused": true, "reason": "owner-legacy" }),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_merge_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: true,
                            next_batch_seq: 99,
                            control_seq: 50,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_promote_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: true,
                            last_promoted_rev: 999,
                            control_seq: 40,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                ],
            )
            .expect("seed owner state nodes");
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(store_pause_id.clone()),
                        tags: vec!["state".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: json!({ "paused": true, "reason": "store-pause" }),
                    },
                    CommitOp::PutNode {
                        id: Some(store_merge_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: false,
                            next_batch_seq: 5,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(store_promote_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: impromptu_store::STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: false,
                            last_promoted_rev: 88,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                ],
            )
            .expect("seed store state nodes");

        seed_status_command(
            &backing,
            "cmd:status-sm-self",
            "agent:alice--worker-1",
            "alice--worker-1",
        );
        seed_status_command(&backing, "cmd:status-sm-alice", "human:alice", "alice--worker-1");

        let handler = FlywheelStatusHandler {
            runtime: Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default())),
        };

        // 1. SingleUser parity with absent and empty `store_members` (0 DDL, 1 probe per status).
        let (su_store, su_counts, _) =
            GuardedNodeReadBackend::wrap_tracked(&backing, false, &[], false, false);
        for create_empty in [false, true] {
            if create_empty {
                ensure_store_members_table(&backing);
            }
            su_counts.reset();
            let summary = read_dispatch_pause_summary(su_store.as_hooked_backend().as_ref()).unwrap();
            assert_eq!(summary["state_id"], "state:store:swarm.task_dispatch.pause");
            assert_eq!(su_counts.members_queries.load(Ordering::SeqCst), 0);

            su_counts.reset();
            let out = handler
                .execute(
                    &status_ctx(su_store.clone(), "cmd:status-sm-self", "alice--worker-1"),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(out["dispatch_pause"]["state_id"], "state:store:swarm.task_dispatch.pause");
            assert_eq!(out["merge_train"]["state_id"], "state:store:flywheel.merge_train.state");
            assert_eq!(out["promote_train"]["state_id"], "state:store:flywheel.promote_train.state");
            assert_eq!(su_counts.members_queries.load(Ordering::SeqCst), 0);
            assert_eq!(su_counts.ddl_calls.load(Ordering::SeqCst), 0);
        }

        // 2. `store_members`-only MultiUser (`store:meta` unset): 0 `state:human:*` reads and
        //    exactly 1 `store_members` query inside `spawn_blocking`.
        put_store_member(&backing, "human:alice", "owner", "active");
        let (store, counts, deny_query) =
            GuardedNodeReadBackend::wrap_tracked(&backing, true, &[], false, false);

        counts.reset();
        let summary = read_dispatch_pause_summary(store.as_hooked_backend().as_ref()).expect("store_members pause summary");
        assert_eq!(summary["state_id"], store_pause_id);
        assert_eq!(summary["reason"], "store-pause");
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 0);

        counts.reset();
        let out_self = handler
            .execute(
                &status_ctx(store.clone(), "cmd:status-sm-self", "alice--worker-1"),
                json!({}),
            )
            .await
            .expect("self status on store_members-only store");
        assert_eq!(out_self["ok"], true);
        assert_eq!(out_self["dispatch_pause"]["state_id"], store_pause_id);
        assert_eq!(out_self["dispatch_pause"]["reason"], "store-pause");
        assert_eq!(out_self["merge_train"]["state_id"], store_merge_id);
        let merge_st: MergeTrainState =
            serde_json::from_value(out_self["merge_train"]["state"].clone()).unwrap();
        assert_eq!((merge_st.paused, merge_st.next_batch_seq, merge_st.control_seq), (false, 5, 0));
        assert_eq!(out_self["promote_train"]["state_id"], store_promote_id);
        let promote_st: PromoteTrainState =
            serde_json::from_value(out_self["promote_train"]["state"].clone()).unwrap();
        assert_eq!(
            (promote_st.paused, promote_st.last_promoted_rev, promote_st.control_seq),
            (false, 88, 0)
        );
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 0);
        assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);

        // Human caller performs 1 query in `verify_active_human_owner` + 1 in `spawn_blocking`.
        counts.reset();
        let out_alice = handler
            .execute(
                &status_ctx(store.clone(), "cmd:status-sm-alice", "alice--worker-1"),
                json!({}),
            )
            .await
            .expect("owner status on store_members-only store");
        assert_eq!(out_alice["merge_train"]["state_id"], store_merge_id);
        assert_eq!(out_alice["promote_train"]["state_id"], store_promote_id);
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);

        // 3. Read-restricted `store_members` fails closed when `store:meta` is unset, then
        //    short-circuits to `Ok(true)` once `store:meta` is set.
        deny_query.store(true, Ordering::SeqCst);
        counts.reset();
        // ADR 0001: state:store:* is always canonical, so dispatch_pause & self status never probe store_members.

        counts.reset();
        assert_eq!(read_dispatch_pause_summary(store.as_hooked_backend().as_ref()).unwrap()["state_id"], store_pause_id);
        let out_sc = handler
            .execute(
                &status_ctx(store, "cmd:status-sm-self", "alice--worker-1"),
                json!({}),
            )
            .await
            .expect("self status short-circuits on store:meta");
        assert_eq!(out_sc["merge_train"]["state_id"], store_merge_id);
        assert_eq!(out_sc["promote_train"]["state_id"], store_promote_id);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn promote_train_and_control_roundtrip_over_authenticated_rpc_post_migration() {
        use crate::promote_train::{MergeTrainState, PromoteTrainState};
        use crate::ui_lane::{
            load_ui_lane_state, save_ui_lane_state, TrackedOverlay, TrackedOverlayState,
            UiLaneState, STATE_UI_LANE_KEY,
        };
        use impromptu_core::state::{SqlVal, STORE_MEMBERS_TABLE, STORE_PRINCIPAL};
        use impromptu_store::{
            connect_in_process_authenticated_for_test, mint_store_auth_token,
            MemoryStoreServerOpener, SharedStoreOpener, StoreOpenParams, StoreServerAuth,
            StoreServerOpener,
        };

        let opener: Arc<dyn StoreServerOpener> =
            Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
        let open_params = StoreOpenParams {
            target: ":memory:".into(),
            ..Default::default()
        };
        let seeded = opener.open(&open_params).expect("open shared :memory:");
        let raw = Arc::clone(&seeded.backend);

        // Seed active Store Owner `human:owner` and non-owner Member `human:bob`.
        impromptu_store::seed_store_owner(raw.as_ref(), DEFAULT_HUMAN_PRINCIPAL).unwrap();
        raw.commit_with_meta(
            STORE_PRINCIPAL,
            &[],
            &[CommitOp::TablePut {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:bob".into()),
                values: std::collections::BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:bob".into())),
                    ("role".into(), SqlVal::Text("member".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("joined_at_ms".into(), SqlVal::Int(1)),
                    ("updated_at_ms".into(), SqlVal::Int(1)),
                ]),
                actor: STORE_PRINCIPAL.into(),
                silent: true,
            }],
            &CommitMeta::default(),
        )
        .unwrap();

        // Seed exact post-`migrate_store_wide_state_v1` layout: canonical
        // `state:store:flywheel.*.state` owned by `"store"`, plus tombstoned
        // legacy `state:human:owner:flywheel.*.state` nodes (`deleted = true`).
        let merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let promote_id = format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let ui_id = format_state_node_id(STORE_PRINCIPAL, STATE_UI_LANE_KEY).unwrap();
        let legacy_ids = [
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap(),
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap(),
            format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_UI_LANE_KEY).unwrap(),
        ];
        let migrated_ui = UiLaneState {
            last_reconciled_rev: Some("824".into()),
            overlays: std::collections::BTreeMap::from([(
                "task-ui-1".into(),
                TrackedOverlay {
                    task_id: "task-ui-1".into(),
                    snapshot_hash: "sha-1".into(),
                    base_rev: Some("824".into()),
                    change_ref: None,
                    state: TrackedOverlayState::Active,
                    reason: None,
                    updated_at_ms: 1_000,
                },
            )]),
            updated_at_ms: 1_000,
            ..Default::default()
        };
        let mut seed_ops = vec![
            CommitOp::PutNode {
                id: Some(merge_id.clone()),
                tags: vec!["state".into(), "flywheel".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::to_value(MergeTrainState {
                    next_batch_seq: 10,
                    ..Default::default()
                })
                .unwrap(),
            },
            CommitOp::PutNode {
                id: Some(promote_id.clone()),
                tags: vec!["state".into(), "flywheel".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::to_value(PromoteTrainState {
                    last_promoted_rev: 824,
                    ..Default::default()
                })
                .unwrap(),
            },
            CommitOp::PutNode {
                id: Some(ui_id.clone()),
                tags: vec!["state".into(), "flywheel".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::to_value(&migrated_ui).unwrap(),
            },
        ];
        for lid in &legacy_ids {
            seed_ops.push(CommitOp::PutNode {
                id: Some(lid.clone()),
                tags: vec!["state".into(), "flywheel".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({ "stale": true }),
            });
            seed_ops.push(CommitOp::DeleteNode {
                id: lid.clone(),
                actor: STORE_PRINCIPAL.into(),
            });
        }
        raw.commit_with_meta(STORE_PRINCIPAL, &[], &seed_ops, &CommitMeta::default())
            .unwrap();
        let raw_store = Store::from_backend_unhooked(Arc::clone(&raw));
        seed_status_command(&raw_store, "cmd:status-rpc", DEFAULT_HUMAN_PRINCIPAL, "lead");

        let secret = [0x42u8; 32];
        let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let owner_tok = mint_store_auth_token(&secret, None, DEFAULT_HUMAN_PRINCIPAL).unwrap();
        let bob_tok = mint_store_auth_token(&secret, None, "human:bob").unwrap();
        let agent_tok = mint_store_auth_token(&secret, None, "agent:lead").unwrap();
        let auth = StoreServerAuth::with_secret(secret, None).with_primary_target(":memory:");

        let connect = |tok: String| -> Arc<dyn StoreBackend> {
            Arc::new(
                connect_in_process_authenticated_for_test(
                    Arc::clone(&opener),
                    auth.clone(),
                    Some(tok),
                    open_params.clone(),
                )
                .expect("connect authenticated RPC store"),
            )
        };
        let admin_rpc = connect(admin_tok);
        let owner_rpc = connect(owner_tok);
        let bob_rpc = connect(bob_tok);
        let agent_rpc = connect(agent_tok);
        assert!(admin_rpc.is_remote_rpc() && owner_rpc.is_remote_rpc());

        let cfg = FlywheelConfig { enabled: true, ..FlywheelConfig::default() };
        let owner_caller = Caller::from_external(DEFAULT_HUMAN_PRINCIPAL).unwrap();
        let admin_rpc_c = Arc::clone(&admin_rpc);
        let owner_rpc_c = Arc::clone(&owner_rpc);
        let promote_id_c = promote_id.clone();
        let merge_id_c = merge_id.clone();
        let ui_id_c = ui_id.clone();
        let cfg_c = cfg.clone();

        tokio::task::spawn_blocking(move || {
            // 1. Negative guards: external Caller::store() / owner="store", arbitrary
            //    state:store:*, and non-owner callers all stay strictly rejected over RPC.
            let store_err = admin_rpc_c
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(promote_id_c.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    }],
                )
                .unwrap_err();
            assert!(store_err.to_string().contains("reserved principal 'store'"), "{store_err}");

            let other_err = owner_rpc_c
                .commit_as(
                    &owner_caller,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("state:store:other.secret".into()),
                        tags: vec!["state".into()],
                        owner: owner_caller.principal.clone(),
                        body: json!({}),
                    }],
                )
                .unwrap_err();
            assert!(other_err.to_string().contains("permission denied"), "{other_err}");

            for (rpc, who) in [(&bob_rpc, "human:bob"), (&agent_rpc, "agent:lead")] {
                let err = rpc
                    .commit_as(
                        &Caller::new(who),
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(promote_id_c.clone()),
                            tags: vec!["state".into(), "flywheel".into()],
                            owner: who.into(),
                            body: json!({}),
                        }],
                    )
                    .unwrap_err();
                assert!(err.to_string().contains("permission denied"), "{who}: {err}");
            }

            // 2. PromoteTrain over shared-socket Admin RPC with human:owner caller (matches lib.rs:1921).
            let train = PromoteTrain::new(
                Arc::clone(&admin_rpc_c),
                owner_caller.clone(),
                Arc::new(RwLock::new(cfg_c.clone())),
            );
            let (mut ui_st, ui_ver) = load_ui_lane_state(&train).unwrap();
            assert!(ui_ver >= 1);
            assert!(ui_st.overlays.contains_key("task-ui-1"), "migrated ui_lane overlay lost");
            ui_st.last_reconciled_rev = Some("900".into());
            ui_st.overlays.insert(
                "task-ui-2".into(),
                TrackedOverlay {
                    task_id: "task-ui-2".into(),
                    snapshot_hash: "sha-2".into(),
                    base_rev: Some("900".into()),
                    change_ref: None,
                    state: TrackedOverlayState::Active,
                    reason: None,
                    updated_at_ms: 2_000,
                },
            );
            let ui_v2 = save_ui_lane_state(&train, &ui_st, ui_ver).unwrap();
            assert!(ui_v2 > ui_ver);
            let (ui_reloaded, _) = load_ui_lane_state(&train).unwrap();
            assert!(ui_reloaded.overlays.contains_key("task-ui-1"));
            assert!(ui_reloaded.overlays.contains_key("task-ui-2"));
            assert_eq!(
                admin_rpc_c.node_get(&ui_id_c).unwrap().unwrap().body["last_reconciled_rev"],
                "900"
            );

            let (mut mt_st, mt_ver) = train.load_merge_train_state().unwrap();
            assert_eq!(mt_st.next_batch_seq, 10);
            mt_st.next_batch_seq = 42;
            train.save_merge_train_state(&mt_st, mt_ver).unwrap();

            let (mut pt_st, pt_ver) = train.load_state().unwrap();
            assert_eq!(pt_st.last_promoted_rev, 824);
            pt_st.last_promoted_rev = 900;
            pt_st.blocked_culprit_cl = Some(999);
            pt_st.blocked_batch_tip = Some(999);
            train.save_state(&pt_st, pt_ver).unwrap();

            // 3. handle_control_rpc pause_train + kick_train(override_culprit_rev=999) over
            //    Principal("human:owner") StoreSessionAuth RPC backend (no culprit_mismatch!).
            let ledger = std::collections::BTreeMap::new();
            let pause_req: ControlReq = serde_json::from_value(json!({
                "action": "pause_train",
                "lane": "both",
                "reason": "maintenance",
            }))
            .unwrap();
            let (pause_resp, _) = handle_control_rpc(
                owner_rpc_c.as_ref(),
                &owner_caller,
                false,
                &cfg_c,
                &pause_req,
                &ledger,
            )
            .expect("pause_train over authenticated RPC");
            assert!(pause_resp.ok);
            assert_eq!(pause_resp.receipt.touched_ids, vec![merge_id_c, promote_id_c]);

            let resume_req: ControlReq = serde_json::from_value(json!({
                "action": "resume_train",
                "lane": "promote",
            }))
            .unwrap();
            let (resume_resp, _) = handle_control_rpc(
                owner_rpc_c.as_ref(),
                &owner_caller,
                false,
                &cfg_c,
                &resume_req,
                &ledger,
            )
            .expect("resume_train over authenticated RPC");
            assert!(resume_resp.ok);

            let kick_req: ControlReq = serde_json::from_value(json!({
                "action": "kick_train",
                "lane": "promote",
                "override_culprit_rev": 999,
                "reason": "verified flake",
                "confirmed": true,
            }))
            .unwrap();
            let (kick_resp, _) = handle_control_rpc(
                owner_rpc_c.as_ref(),
                &owner_caller,
                false,
                &cfg_c,
                &kick_req,
                &ledger,
            )
            .expect("kick_train override_culprit_rev over authenticated RPC");
            assert!(kick_resp.ok);
        })
        .await
        .unwrap();

        // 4. flywheel.status sees the live updated state:store:* nodes (not frozen at 824).
        let handler = FlywheelStatusHandler {
            runtime: Arc::new(FlywheelCommandRuntime::new(cfg)),
        };
        let status = handler
            .execute(
                &status_ctx(Store::from_backend_unhooked(owner_rpc), "cmd:status-rpc", "lead"),
                json!({}),
            )
            .await
            .expect("flywheel.status over RPC");
        assert_eq!(status["merge_train"]["state_id"], merge_id);
        assert_eq!(status["merge_train"]["state"]["next_batch_seq"], 42);
        assert_eq!(status["merge_train"]["state"]["paused"], true);
        assert_eq!(status["promote_train"]["state_id"], promote_id);
        assert_eq!(status["promote_train"]["state"]["last_promoted_rev"], 900);
        assert_eq!(status["promote_train"]["state"]["overridden_culprit_rev"], 999);
        assert!(status["promote_train"]["state"]["blocked_culprit_cl"].is_null());

        // 5. None of the tombstoned legacy state:human:owner:flywheel.*.state nodes were resurrected.
        for lid in &legacy_ids {
            assert!(
                raw_store.node_get(lid).unwrap().is_none(),
                "legacy node {lid} must stay tombstoned"
            );
        }
    }
}
