//! Flywheel inline fleet-control & DAG-sync RPC (`flywheel/control`, `specs/flywheel.md` §§3.1–3.4).
//!
//! All mutations are fail-closed to verified `human:*` callers, enforce optimistic CAS
//! preconditions (`expected_version`), emit typed `trace.flywheel_control` audit events, and return
//! a structured [`ProofReceipt`] carrying canonical [`DoorClass`] metadata and optional `Undo`
//! payloads. Remains strictly decoupled from `packages/tasks` and `packages/swarm` (Edge Case #9).

#[path = "control_dag.rs"]
mod control_dag;

use crate::coordination_health::{extract_task_id_refs, is_terminal_task};
use control_dag::{exec_archive_retired_suite, exec_sync_dag_edges};
use crate::health::{health_snapshot_node_id, FLYWHEEL_HEALTH_SNAPSHOT_TAG};
use crate::promote_train::{
    MergeTrainState, PromoteTrain, PromoteTrainState, STATE_MERGE_TRAIN_KEY,
    STATE_PROMOTE_TRAIN_KEY,
};
use crate::triage::{verify_human_triage_caller, TriageRpcError};
use crate::FlywheelConfig;
use impromptu_core::state::is_effective_multi_user_backend;
use impromptu_core::state::{
    epoch_now_ms, format_state_node_id, is_human_principal, normalize_tags, opt_trimmed_str,
    Caller, CommitError, CommitOp, Handle, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt, STORE_PRINCIPAL,
};
pub use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const METHOD_FLYWHEEL_CONTROL: &str = "flywheel/control";
pub const EVENT_TRACE_FLYWHEEL_CONTROL: &str = "trace.flywheel_control";
pub const UNPARK_ALL_ONE_WAY_THRESHOLD: usize = 3;
pub const MAX_BATCH_TASK_IDS: usize = 100;
pub const MAX_CONTROL_REASON_CHARS: usize = 512;

const OWNER_PRINCIPAL: &str = "human:owner";
const TAG_TASK: &str = "task";
const TAG_PARKED: &str = "parked";
const TAG_CIRCUIT_OPEN: &str = "circuit-open";
const TAG_MANUAL: &str = "manual";
const TAG_NEEDS_DECISION: &str = "needs_decision";
const TAG_STOPPED: &str = "stopped";
const TAG_USER_STOPPED: &str = "user_stopped";
const TAG_TASK_CONTAINER: &str = "task:container";
const TAG_STATUS_PREFIX: &str = "status:";
const TAG_STATUS_TODO: &str = "status:todo";
const TAG_STATUS_BLOCKED: &str = "status:blocked";
const STATUS_TODO: &str = "todo";
const STATUS_APPROVED: &str = "approved";
const STATUS_IN_REVIEW: &str = "in_review";
const STATUS_BLOCKED: &str = "blocked";
const BLOCKED_KIND_PARKED: &str = "parked";
const BLOCKED_KIND_DEPENDENCY: &str = "dependency";
const PARKED_STAGE_CANARY: &str = "canary";
const EDGE_KIND_DEPENDS_ON: &str = "depends_on";
const EDGE_KIND_CHILD_OF: &str = "child_of";
const EVENT_TASK_UNBLOCKED: &str = "task.unblocked";
const CONTROL_ENDPOINT: &str = "/api/flywheel/control";
const COORDINATION_AXIOMS_SUITE_ID: &str = "coordination-axioms";
const EVENT_DISPATCH_PAUSE: &str = "task_dispatch.pause";
const EVENT_DISPATCH_RESUME: &str = "task_dispatch.resume";
const TAG_KIND_POLICY: &str = "kind:policy";
const DEFAULT_DISPATCH_PAUSE_KEY: &str = "swarm.task_dispatch.pause";
pub const POLICY_TASK_DISPATCH_PAUSE_ID: &str = "policy:swarm.task_dispatch.pause";
const DEFAULT_DISPATCH_STATE_KEY: &str = "swarm.task_dispatch.state";

const RETRY_RESET_BODY_KEYS: &[&str] = &[
    "parked",
    "circuit_open",
    "circuit_opened_at_ms",
    "parked_stage",
    "parked_reason",
    "consecutive_failures",
    "submit_consecutive_failures",
    "submit_next_retry_at_ms",
    "canary_failures",
    "next_canary_retry_at_ms",
    "last_dispatch_deferred",
    "last_canary_deferred",
    "dispatch_attempts",
    "needs_redispatch",
];

/// Reversible action descriptor returned inside [`ProofReceipt::undo`] for `two_way` mutations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UndoHint {
    pub action: String,
    pub label: String,
    pub endpoint: String,
    pub payload: Value,
}

/// Compact mutation receipt returned by all `POST /api/flywheel/*` control and triage endpoints
/// (`specs/flywheel.md` §3.1, §3.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofReceipt {
    pub op_id: String,
    pub store_seq: u64,
    pub door: DoorClass,
    pub actor: String,
    #[serde(default)]
    pub touched_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<UndoHint>,
}

pub(crate) fn resolve_receipt_op_id(op_id: Option<&str>, prefix: &str, store_seq: u64) -> String {
    op_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{prefix}-{store_seq}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    UnparkTask,
    ReparkTask,
    UnparkAll,
    PauseDispatch,
    ResumeDispatch,
    ResetBreaker,
    PauseTrain,
    ResumeTrain,
    KickTrain,
    SyncDagEdges,
    ArchiveRetiredSuite,
}

impl ControlAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnparkTask => "unpark_task",
            Self::ReparkTask => "repark_task",
            Self::UnparkAll => "unpark_all",
            Self::PauseDispatch => "pause_dispatch",
            Self::ResumeDispatch => "resume_dispatch",
            Self::ResetBreaker => "reset_breaker",
            Self::PauseTrain => "pause_train",
            Self::ResumeTrain => "resume_train",
            Self::KickTrain => "kick_train",
            Self::SyncDagEdges => "sync_dag_edges",
            Self::ArchiveRetiredSuite => "archive_retired_suite",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrainLane {
    Submit,
    Promote,
    Both,
}

impl TrainLane {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::Promote => "promote",
            Self::Both => "both",
        }
    }

    pub const fn includes_submit(self) -> bool {
        matches!(self, Self::Submit | Self::Both)
    }

    pub const fn includes_promote(self) -> bool {
        matches!(self, Self::Promote | Self::Both)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ControlReq {
    pub action: ControlAction,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub task_ids: Vec<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub lane: Option<TrainLane>,
    #[serde(default)]
    pub override_culprit_rev: Option<u64>,
    #[serde(default)]
    pub unpark_canary_tasks: bool,
    #[serde(default)]
    pub dry_run: Option<bool>,
    #[serde(default)]
    pub suite_id: Option<String>,
    #[serde(default)]
    pub restore: bool,
    #[serde(default)]
    pub prev_status: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub confirm_token: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
    #[serde(default)]
    pub caller_principal: Option<String>,
    #[serde(default)]
    pub store_path: Option<String>,
    #[serde(default)]
    pub http_envelope: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct UnparkItemOutcome {
    pub task_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpark_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DagEdgePreview {
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub dst_terminal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DagUnresolvedRef {
    pub src: String,
    pub dst: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ControlResp {
    pub ok: bool,
    pub action: String,
    pub changed: bool,
    pub receipt: ProofReceipt,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub detail: Value,
}

#[derive(Clone, Debug)]
pub enum ControlError {
    PermissionDenied(String),
    InvalidParams {
        code: &'static str,
        message: String,
        detail: Option<Value>,
    },
    NotFound(String),
    Conflict {
        code: &'static str,
        message: String,
        current: Option<Value>,
    },
    Internal(String),
}

impl ControlError {
    pub fn bad(message: impl Into<String>) -> Self {
        Self::InvalidParams {
            code: "invalid_params",
            message: message.into(),
            detail: None,
        }
    }

    pub fn conflict(
        code: &'static str,
        message: impl Into<String>,
        current: Option<Value>,
    ) -> Self {
        Self::Conflict {
            code,
            message: message.into(),
            current,
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::PermissionDenied(_) => 403,
            Self::InvalidParams { .. } => 400,
            Self::NotFound(_) => 404,
            Self::Conflict { .. } => 409,
            Self::Internal(_) => 500,
        }
    }

    pub fn to_json_body(&self) -> Value {
        match self {
            Self::PermissionDenied(m) => json!({
                "ok": false,
                "code": "forbidden",
                "error": m,
            }),
            Self::InvalidParams {
                code,
                message,
                detail,
            } => {
                let mut v = json!({
                    "ok": false,
                    "code": code,
                    "error": message,
                });
                if let (Some(obj), Some(d)) = (v.as_object_mut(), detail) {
                    obj.insert("detail".into(), d.clone());
                }
                v
            }
            Self::NotFound(m) => json!({
                "ok": false,
                "code": "not_found",
                "error": m,
            }),
            Self::Conflict {
                code,
                message,
                current,
            } => {
                let mut v = json!({
                    "ok": false,
                    "code": code,
                    "error": message,
                });
                if let (Some(obj), Some(c)) = (v.as_object_mut(), current) {
                    obj.insert("current".into(), c.clone());
                    if let Some(cv) = c.get("version").and_then(Value::as_u64) {
                        obj.insert("current_version".into(), json!(cv));
                    }
                }
                v
            }
            Self::Internal(m) => json!({
                "ok": false,
                "code": "internal_error",
                "error": m,
            }),
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionDenied(m) | Self::NotFound(m) | Self::Internal(m) => f.write_str(m),
            Self::InvalidParams { message, .. } | Self::Conflict { message, .. } => {
                f.write_str(message)
            }
        }
    }
}

impl From<TriageRpcError> for ControlError {
    fn from(err: TriageRpcError) -> Self {
        match err {
            TriageRpcError::PermissionDenied(m) => Self::PermissionDenied(m),
            TriageRpcError::InvalidParams(m) => Self::bad(m),
            TriageRpcError::NotFound(m) => Self::NotFound(m),
            TriageRpcError::Conflict(m) => Self::conflict("conflict", m, None),
            TriageRpcError::Internal(m) => Self::Internal(m),
        }
    }
}

/// Optional follow-up side effects the caller executes after a synchronous [`handle_control_rpc`]
/// commit (waking in-process train lanes or running a targeted `coordination-axioms` recheck).
#[derive(Clone, Debug, Default)]
pub struct ControlFollowUp {
    pub wake_submit: bool,
    pub wake_promote: bool,
    pub clear_submit_cooldowns: bool,
    pub recheck_suite_id: Option<String>,
}

/// Executes a `flywheel/control` action against `store` with fail-closed human caller checks,
/// optimistic CAS preconditions, `trace.flywheel_control` audit logging, and [`ProofReceipt`].
pub fn handle_control_rpc(
    store: &dyn StoreBackend,
    caller: &Caller,
    is_trusted_host: bool,
    config: &FlywheelConfig,
    req: &ControlReq,
    ledger_parked: &BTreeMap<String, LedgerParkSnapshot>,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let actor =
        verify_human_triage_caller(caller, is_trusted_host, req.caller_principal.as_deref())?;
    let commit_caller = if is_trusted_host {
        Caller::from_external(&actor).map_err(ControlError::PermissionDenied)?
    } else {
        caller.clone()
    };
    let reason = normalize_reason(req.reason.as_deref())?;
    let op_id = opt_trimmed_str(req.client_op_id.as_deref()).map(str::to_string);
    let now_ms = store.now_ms().max(epoch_now_ms());
    let ctx = ExecCtx {
        store,
        commit_caller: &commit_caller,
        host_caller: caller,
        actor: &actor,
        config,
        op_id,
        reason,
        now_ms,
        ledger_parked,
    };

    match req.action {
        ControlAction::UnparkTask => exec_unpark_task(&ctx, req),
        ControlAction::ReparkTask => exec_repark_task(&ctx, req),
        ControlAction::UnparkAll => exec_unpark_all(&ctx, req),
        ControlAction::PauseTrain | ControlAction::ResumeTrain | ControlAction::KickTrain => {
            exec_train_control(&ctx, req)
        }
        ControlAction::SyncDagEdges => exec_sync_dag_edges(&ctx, req),
        ControlAction::ArchiveRetiredSuite => exec_archive_retired_suite(&ctx, req),
        ControlAction::PauseDispatch
        | ControlAction::ResumeDispatch
        | ControlAction::ResetBreaker => exec_dispatch_control(&ctx, req),
    }
}

/// Reads active task park markers from the dispatcher state ledger (if present) so `unpark_task`,
/// `unpark_all`, and `reset_breaker` see ledger-only parks and stamp `circuit_reset_at_ms` and
/// `unpark_epoch` strictly above any prior consumed watermark.
pub fn load_ledger_park_snapshots(store: &dyn StoreBackend) -> BTreeMap<String, LedgerParkSnapshot> {
    let mut out: BTreeMap<String, LedgerParkSnapshot> = BTreeMap::new();
    let owners: &[&str] = if is_effective_multi_user_backend(store).unwrap_or(true) {
        &[STORE_PRINCIPAL]
    } else {
        &[STORE_PRINCIPAL, OWNER_PRINCIPAL]
    };
    for &owner in owners {
        let Ok(sid) = format_state_node_id(owner, DEFAULT_DISPATCH_STATE_KEY) else {
            continue;
        };
        let Ok(Some(node)) = store.node_get(&sid) else {
            continue;
        };
        if node.deleted {
            continue;
        }
        let Some(tasks) = node.body.get("tasks").and_then(Value::as_object) else {
            continue;
        };
        for (tid, rec) in tasks {
            let parked = rec.get("parked").and_then(Value::as_bool).unwrap_or(false);
            let consumed = rec
                .get("consumed_circuit_reset_ms")
                .and_then(Value::as_i64)
                .filter(|&v| v > 0);
            let last_epoch = rec
                .get("last_unpark_epoch")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let entry = out.entry(tid.clone()).or_default();
            entry.parked |= parked;
            entry.consumed_circuit_reset_ms = match (entry.consumed_circuit_reset_ms, consumed) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            entry.last_unpark_epoch = entry.last_unpark_epoch.max(last_epoch);
        }
    }
    out
}

fn exec_dispatch_control(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let state_id = POLICY_TASK_DISPATCH_PAUSE_ID.to_string();
    let state_caller = ctx.commit_caller.clone();
    let existing = ctx
        .store
        .node_get(&state_id)
        .map_err(ControlError::Internal)?;
    let legacy_state_id =
        if !is_effective_multi_user_backend(ctx.store).map_err(ControlError::Internal)? {
            format_state_node_id(OWNER_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY).ok()
        } else {
            None
        };
    let legacy_existing = match legacy_state_id.as_deref() {
        Some(lid) => ctx.store.node_get(lid).map_err(ControlError::Internal)?,
        None => None,
    };
    let (prev_ver, prev_paused, prev_reason) = match (&existing, &legacy_existing) {
        (Some(n), _) if !n.deleted => (
            n.version,
            n.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
            opt_trimmed_str(n.body.get("reason").and_then(Value::as_str)).map(str::to_string),
        ),
        (_, Some(ln)) if !ln.deleted => (
            0,
            ln.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
            opt_trimmed_str(ln.body.get("reason").and_then(Value::as_str)).map(str::to_string),
        ),
        _ => (0, false, None),
    };
    if let Some(expected) = req.expected_version {
        if prev_ver != expected {
            return Err(ControlError::conflict(
                "version_conflict",
                format!(
                    "dispatch pause state version conflict: expected {expected}, current {prev_ver}"
                ),
                Some(json!({
                    "state_id": state_id,
                    "version": prev_ver,
                    "paused": prev_paused,
                    "reason": prev_reason,
                })),
            ));
        }
    }

    let (door, next_paused, reset_circuit, event_kind, undo) = match req.action {
        ControlAction::PauseDispatch => (
            DoorClass::TwoWay,
            true,
            false,
            EVENT_DISPATCH_PAUSE,
            Some(UndoHint {
                action: ControlAction::ResumeDispatch.as_str().to_string(),
                label: "Resume dispatch".to_string(),
                endpoint: CONTROL_ENDPOINT.to_string(),
                payload: json!({ "action": ControlAction::ResumeDispatch.as_str() }),
            }),
        ),
        ControlAction::ResumeDispatch => (
            DoorClass::TwoWay,
            false,
            false,
            EVENT_DISPATCH_RESUME,
            Some(UndoHint {
                action: ControlAction::PauseDispatch.as_str().to_string(),
                label: "Pause dispatch".to_string(),
                endpoint: CONTROL_ENDPOINT.to_string(),
                payload: json!({
                    "action": ControlAction::PauseDispatch.as_str(),
                    "reason": prev_reason.as_deref().or(ctx.reason.as_deref()),
                }),
            }),
        ),
        ControlAction::ResetBreaker => (
            DoorClass::OneWay,
            false,
            true,
            EVENT_DISPATCH_RESUME,
            None,
        ),
        _ => unreachable!(),
    };

    let mut body = json!({
        "paused": next_paused,
        "updated_by": ctx.actor,
        "updated_at_ms": ctx.now_ms,
    });
    if let Some(obj) = body.as_object_mut() {
        if let Some(ref r) = ctx.reason {
            obj.insert("reason".into(), Value::String(r.clone()));
        }
        if next_paused {
            obj.insert("paused_by".into(), Value::String(ctx.actor.to_string()));
            obj.insert("paused_at_ms".into(), json!(ctx.now_ms));
        } else {
            obj.insert("resumed_by".into(), Value::String(ctx.actor.to_string()));
            obj.insert("resumed_at_ms".into(), json!(ctx.now_ms));
        }
        if reset_circuit {
            obj.insert("reset_circuit".into(), Value::Bool(true));
            obj.insert("reset_by".into(), Value::String(ctx.actor.to_string()));
        }
    }

    let mut preconds = vec![Precondition::NodeVersion {
        id: state_id.clone(),
        expected: prev_ver,
    }];
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(state_id.clone()),
            tags: vec![TAG_KIND_POLICY.to_string()],
            owner: impromptu_core::state::OMITTED_ACTOR.to_string(),
            body,
        },
        CommitOp::EmitEvent {
            kind: event_kind.to_string(),
            actor: state_caller.principal.clone(),
            target: state_id.clone(),
            payload: json!({
                "action": req.action.as_str(),
                "paused": next_paused,
                "reset_circuit": reset_circuit,
                "reason": ctx.reason,
                "actor": ctx.actor,
                "at_ms": ctx.now_ms,
            }),
        },
    ];
    let mut legacy_cleanup: Option<(String, u64)> = None;
    if let (Some(lid), Some(ln)) = (legacy_state_id.as_ref(), legacy_existing.as_ref()) {
        if !ln.deleted {
            if state_caller.principal == OWNER_PRINCIPAL {
                preconds.push(Precondition::NodeVersion {
                    id: lid.clone(),
                    expected: ln.version,
                });
                ops.push(CommitOp::DeleteNode {
                    id: lid.clone(),
                    actor: state_caller.principal.clone(),
                });
            } else {
                legacy_cleanup = Some((lid.clone(), ln.version));
            }
        }
    }
    let mut touched = vec![state_id.clone()];
    let mut unparked_canary_ids = Vec::new();
    let mut any_approved = false;

    let mut canary_preconds = Vec::new();
    let mut canary_ops = Vec::new();
    if req.action == ControlAction::ResetBreaker && req.unpark_canary_tasks {
        let tasks = control_dag::load_all_active_tasks(ctx.store).map_err(ControlError::Internal)?;
        for (tid, node) in tasks {
            if !is_canary_parked_task(&node) {
                continue;
            }
            let ledger = ctx.ledger_parked.get(&tid);
            if let Ok((pre, op, info)) = build_unpark_task_mutation(
                &node,
                ctx.actor,
                ctx.reason.as_deref(),
                ctx.now_ms,
                ledger,
            ) {
                if info.next_status == STATUS_APPROVED {
                    any_approved = true;
                }
                canary_preconds.push(pre);
                canary_ops.push(op);
                touched.push(tid.clone());
                unparked_canary_ids.push(tid);
            }
        }
    }

    // Commit canary task unparks under the verified `human:*` operator (`ctx.commit_caller`) when
    // `state_caller` is `"store"` / `"human:owner"` on behalf of another authorized admin (e.g.
    // `human:ops`), preserving authentic task provenance and satisfying `LandingGate`'s human-only
    // `unpark_*` guard. When both principals match, bundle everything into one Store commit.
    let split_canary =
        !canary_ops.is_empty() && state_caller.principal != ctx.commit_caller.principal;
    if !split_canary {
        preconds.append(&mut canary_preconds);
        ops.append(&mut canary_ops);
    }

    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
        actor: state_caller.principal.clone(),
        target: state_id.clone(),
        payload: json!({
            "action": req.action.as_str(),
            "door": door.as_str(),
            "actor": ctx.actor,
            "paused": next_paused,
            "reset_circuit": reset_circuit,
            "unpark_canary_tasks": req.unpark_canary_tasks,
            "unparked_canary_task_ids": unparked_canary_ids,
            "reason": ctx.reason,
            "op_id": ctx.op_id,
        }),
    });

    // Commit canary task unparks first so a task CAS conflict never leaves a committed
    // `trace.flywheel_control` event claiming those tasks were unparked.
    if split_canary {
        ctx.store
            .commit_as(ctx.commit_caller, &canary_preconds, &canary_ops)
            .map_err(|e| map_commit_err(e, None))?;
    }
    let committed = ctx
        .store
        .commit_as(&state_caller, &preconds, &ops)
        .map_err(|e| map_commit_err(e, None))?;
    if let Some((lid, lver)) = legacy_cleanup {
        let _ = ctx.store.commit_as(
            &Caller::new(OWNER_PRINCIPAL),
            &[Precondition::NodeVersion { id: lid.clone(), expected: lver }],
            &[CommitOp::DeleteNode { id: lid, actor: OWNER_PRINCIPAL.to_string() }],
        );
    }
    let new_ver = committed
        .nodes
        .iter()
        .find(|n| n.id == state_id)
        .map_or(prev_ver + 1, |n| n.version);
    let changed = reset_circuit
        || prev_paused != next_paused
        || (next_paused && prev_reason != ctx.reason)
        || !unparked_canary_ids.is_empty();

    let mut detail = json!({
        "state_id": state_id,
        "paused": next_paused,
        "reset_circuit": reset_circuit,
        "reason": ctx.reason,
        "updated_by": ctx.actor,
        "updated_at_ms": ctx.now_ms,
        "version": new_ver,
    });
    if req.action == ControlAction::ResetBreaker {
        if let Some(obj) = detail.as_object_mut() {
            obj.insert(
                "unparked_canary_task_ids".into(),
                json!(unparked_canary_ids),
            );
        }
    }

    Ok((
        ControlResp {
            ok: true,
            action: req.action.as_str().to_string(),
            changed,
            receipt: ProofReceipt {
                op_id: resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                store_seq: committed.head_seq,
                door,
                actor: ctx.actor.to_string(),
                touched_ids: touched,
                undo,
            },
            detail,
        },
        ControlFollowUp {
            wake_submit: any_approved,
            wake_promote: any_approved,
            clear_submit_cooldowns: any_approved,
            recheck_suite_id: None,
        },
    ))
}

/// Applies the follow-up wake/cooldown actions from [`handle_control_rpc`] to a live
/// [`PromoteTrain`] handle when one is running in the same process.
pub fn apply_train_follow_up(train: &PromoteTrain, follow_up: &ControlFollowUp) {
    if follow_up.clear_submit_cooldowns {
        train.clear_all_candidate_cooldowns();
    }
    if follow_up.wake_submit {
        train.wake_submit_lane();
    }
    if follow_up.wake_promote {
        train.wake_promote_lane();
    }
    if follow_up.wake_submit || follow_up.wake_promote {
        train.wake_ui_lane();
    }
}

/// Snapshot of a single task's park record from the dispatcher state ledger (supplied by the
/// caller without coupling `packages/flywheel` to sibling plugin state keys).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LedgerParkSnapshot {
    pub parked: bool,
    pub consumed_circuit_reset_ms: Option<i64>,
    pub last_unpark_epoch: u64,
}

struct ExecCtx<'a> {
    store: &'a dyn StoreBackend,
    commit_caller: &'a Caller,
    host_caller: &'a Caller,
    actor: &'a str,
    config: &'a FlywheelConfig,
    op_id: Option<String>,
    reason: Option<String>,
    now_ms: i64,
    ledger_parked: &'a BTreeMap<String, LedgerParkSnapshot>,
}

fn normalize_reason(raw: Option<&str>) -> Result<Option<String>, ControlError> {
    let Some(trimmed) = opt_trimmed_str(raw) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_CONTROL_REASON_CHARS {
        return Err(ControlError::bad(format!(
            "reason exceeds {MAX_CONTROL_REASON_CHARS} characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn has_tag(tags: &[String], needle: &str) -> bool {
    tags.iter().any(|t| t.eq_ignore_ascii_case(needle))
}

fn task_status_lc(node: &Node) -> String {
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix(TAG_STATUS_PREFIX))
        .or_else(|| node.body.get("status").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(STATUS_TODO)
        .to_ascii_lowercase()
}

fn task_summary_json(node: &Node) -> Value {
    json!({
        "task_id": node.id,
        "version": node.version,
        "status": task_status_lc(node),
        "parked": has_tag(&node.tags, TAG_PARKED)
            || node.body.get("parked").and_then(Value::as_bool) == Some(true),
        "circuit_open": has_tag(&node.tags, TAG_CIRCUIT_OPEN)
            || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true),
        "parked_stage": node.body.get("parked_stage").and_then(Value::as_str),
        "parked_reason": node.body.get("parked_reason").and_then(Value::as_str),
        "unpark_epoch": node.body.get("unpark_epoch").and_then(Value::as_u64).unwrap_or(0),
        "unpark_by": node.body.get("unpark_by").and_then(Value::as_str),
        "unpark_at_ms": node.body.get("unpark_at_ms").and_then(Value::as_i64),
        "updated_at": node.updated_at,
    })
}

fn is_task_parked_for_unpark(
    node: &Node,
    status: &str,
    ledger: Option<&LedgerParkSnapshot>,
) -> bool {
    if has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("parked").and_then(Value::as_bool) == Some(true)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || opt_trimmed_str(node.body.get("parked_reason").and_then(Value::as_str)).is_some()
        || opt_trimmed_str(node.body.get("parked_stage").and_then(Value::as_str)).is_some()
        || node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k.trim().eq_ignore_ascii_case(BLOCKED_KIND_PARKED))
        || node.body.get("stopped").and_then(Value::as_bool) == Some(true)
        || has_tag(&node.tags, TAG_STOPPED)
        || has_tag(&node.tags, TAG_USER_STOPPED)
    {
        return true;
    }
    let Some(l) = ledger.filter(|l| l.parked) else {
        return false;
    };
    let fresh_reset = node
        .body
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0)
        .is_some_and(|ts| l.consumed_circuit_reset_ms.is_none_or(|prev| ts > prev));
    let epoch = node
        .body
        .get("unpark_epoch")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let human_epoch = epoch > l.last_unpark_epoch
        && node
            .body
            .get("unpark_by")
            .and_then(Value::as_str)
            .is_some_and(is_human_principal);
    status == STATUS_BLOCKED || (!fresh_reset && !human_epoch)
}

/// Wire projection of `impromptu_tasks::types::ExternalHold` (kept local because
/// `impromptu_flywheel` has no normal dependency on `impromptu_tasks`; verified 1:1 in tests).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalHoldWire {
    target: String,
    reason: String,
    #[serde(default)]
    set_at_ms: Option<i64>,
}

/// Returns `true` iff `node.body.external_hold` carries a valid active external hold matching
/// `impromptu_tasks::types::external_hold_of`.
pub(crate) fn has_active_external_hold(node: &Node) -> bool {
    let Some(val) = node.body.get("external_hold").filter(|v| !v.is_null()) else {
        return false;
    };
    let Ok(hold) = serde_json::from_value::<ExternalHoldWire>(val.clone()) else {
        return false;
    };
    !hold.target.trim().is_empty()
        && !hold.reason.trim().is_empty()
        && hold.set_at_ms.is_none_or(|ts| ts > 0)
}

/// Returns `true` iff `node` is an unparkable canary-parked task (used by `reset_breaker` when
/// `unpark_canary_tasks = true`).
pub fn is_canary_parked_task(node: &Node) -> bool {
    if node.deleted
        || !has_tag(&node.tags, TAG_TASK)
        || is_terminal_task(&node.tags, &node.body)
        || has_active_external_hold(node)
    {
        return false;
    }
    let stage_canary = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(PARKED_STAGE_CANARY));
    let canary_fails = node
        .body
        .get("canary_failures")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        > 0;
    let is_parked = has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("parked").and_then(Value::as_bool) == Some(true)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || stage_canary;
    is_parked && (stage_canary || canary_fails)
}

/// Builds a single atomic CAS unpark mutation for `node` (`specs/flywheel.md` §3.3).
pub fn build_unpark_task_mutation(
    node: &Node,
    actor: &str,
    reason: Option<&str>,
    now_ms: i64,
    ledger: Option<&LedgerParkSnapshot>,
) -> Result<(Precondition, CommitOp, UnparkComputed), ControlError> {
    if node.deleted || !has_tag(&node.tags, TAG_TASK) {
        return Err(ControlError::NotFound(format!(
            "task '{}' not found",
            node.id
        )));
    }
    let prev_status = task_status_lc(node);
    if is_terminal_task(&node.tags, &node.body)
        || matches!(
            prev_status.as_str(),
            "landed" | "merged" | "superseded" | "wontfix" | "duplicate"
        )
    {
        return Err(ControlError::conflict(
            "terminal_task",
            format!(
                "cannot unpark task '{}' in terminal status '{prev_status}'",
                node.id
            ),
            Some(task_summary_json(node)),
        ));
    }
    if has_active_external_hold(node) {
        return Err(ControlError::conflict(
            "held_external",
            format!(
                "task '{}' is held externally; clear external_hold to resume",
                node.id
            ),
            Some(task_summary_json(node)),
        ));
    }
    if !is_task_parked_for_unpark(node, &prev_status, ledger) {
        return Err(ControlError::conflict(
            "not_parked",
            format!("task '{}' is not parked", node.id),
            Some(task_summary_json(node)),
        ));
    }

    let has_submitted_cl = node
        .body
        .get("submitted_cl")
        .and_then(Value::as_u64)
        .is_some_and(|cl| cl > 0);
    let prev_stage = opt_trimmed_str(node.body.get("parked_stage").and_then(Value::as_str))
        .map(str::to_string);
    let prev_parked_reason =
        opt_trimmed_str(node.body.get("parked_reason").and_then(Value::as_str))
            .map(str::to_string);
    let prev_circuit_open = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true);

    let next_status = if prev_status == STATUS_APPROVED
        || (has_submitted_cl
            && prev_stage
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case(PARKED_STAGE_CANARY)))
    {
        STATUS_APPROVED
    } else if prev_status == STATUS_IN_REVIEW {
        STATUS_IN_REVIEW
    } else {
        STATUS_TODO
    };

    let mut new_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            !t.starts_with(TAG_STATUS_PREFIX)
                && !t.eq_ignore_ascii_case(TAG_PARKED)
                && !t.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN)
                && !t.eq_ignore_ascii_case(TAG_STOPPED)
                && !t.eq_ignore_ascii_case(TAG_USER_STOPPED)
        })
        .cloned()
        .collect();
    new_tags.push(format!("{TAG_STATUS_PREFIX}{next_status}"));
    let new_tags = normalize_tags(new_tags).map_err(ControlError::Internal)?;

    let mut body = node.body.clone();
    let obj = body
        .as_object_mut()
        .ok_or_else(|| ControlError::Internal(format!("task '{}' body is not an object", node.id)))?;

    let archived = json!({
        "prev_status": prev_status,
        "parked_stage": prev_stage,
        "parked_reason": prev_parked_reason,
        "circuit_open": prev_circuit_open,
        "unpark_by": actor,
        "unpark_at_ms": now_ms,
        "reason": reason,
    });
    for key in RETRY_RESET_BODY_KEYS {
        obj.remove(*key);
    }
    obj.remove("stopped");
    if obj
        .get("blocked_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.trim().eq_ignore_ascii_case(BLOCKED_KIND_PARKED))
    {
        obj.remove("blocked_kind");
        obj.remove("blocked_reason");
    }

    let prev_epoch = obj
        .get("unpark_epoch")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(ledger.map_or(0, |l| l.last_unpark_epoch));
    let next_epoch = prev_epoch.saturating_add(1).max(1);
    let prev_reset = obj
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let ledger_reset = ledger
        .and_then(|l| l.consumed_circuit_reset_ms)
        .unwrap_or(0);
    let next_reset = now_ms
        .max(prev_reset.saturating_add(1))
        .max(ledger_reset.saturating_add(1))
        .max(1);

    obj.insert("status".into(), Value::String(next_status.to_string()));
    obj.insert("unpark_epoch".into(), json!(next_epoch));
    obj.insert("unpark_at_ms".into(), json!(now_ms));
    obj.insert("unpark_by".into(), Value::String(actor.to_string()));
    obj.insert("circuit_reset_at_ms".into(), json!(next_reset));
    obj.insert("last_unpark".into(), archived);
    obj.insert("updated_at_ms".into(), json!(now_ms));

    let pre = Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    };
    let op = CommitOp::PutNode {
        id: Some(node.id.clone()),
        tags: new_tags,
        owner: crate::channel::preserved_update_owner(&node.owner, actor),
        body,
    };
    Ok((
        pre,
        op,
        UnparkComputed {
            prev_status,
            next_status: next_status.to_string(),
            prev_parked_reason,
            unpark_epoch: next_epoch,
            circuit_reset_at_ms: next_reset,
        },
    ))
}

#[derive(Clone, Debug)]
pub struct UnparkComputed {
    pub prev_status: String,
    pub next_status: String,
    pub prev_parked_reason: Option<String>,
    pub unpark_epoch: u64,
    pub circuit_reset_at_ms: i64,
}

fn map_commit_err(err: CommitError, current: Option<Value>) -> ControlError {
    match err {
        CommitError::PermissionDenied(m) => ControlError::PermissionDenied(m),
        CommitError::PreconditionFailed(m) => {
            ControlError::conflict("version_conflict", m, current)
        }
        CommitError::Validation(m) => ControlError::bad(m),
        other => ControlError::Internal(other.to_string()),
    }
}

fn exec_unpark_task(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let task_id = opt_trimmed_str(req.task_id.as_deref())
        .ok_or_else(|| ControlError::bad("unpark_task requires non-empty 'task_id'"))?;
    let node = ctx
        .store
        .node_get(task_id)
        .map_err(ControlError::Internal)?
        .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
        .ok_or_else(|| ControlError::NotFound(format!("task '{task_id}' not found")))?;
    if let Some(expected) = req.expected_version {
        if node.version != expected {
            return Err(ControlError::conflict(
                "version_conflict",
                format!(
                    "task '{task_id}' version conflict: expected {expected}, current {}",
                    node.version
                ),
                Some(task_summary_json(&node)),
            ));
        }
    }

    let ledger = ctx.ledger_parked.get(task_id);
    let (pre, put_op, info) = build_unpark_task_mutation(
        &node,
        ctx.actor,
        ctx.reason.as_deref(),
        ctx.now_ms,
        ledger,
    )?;
    let trace_op = CommitOp::EmitEvent {
        kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
        actor: ctx.commit_caller.principal.clone(),
        target: task_id.to_string(),
        payload: json!({
            "action": ControlAction::UnparkTask.as_str(),
            "door": DoorClass::TwoWay.as_str(),
            "actor": ctx.actor,
            "task_id": task_id,
            "prev_status": info.prev_status,
            "status": info.next_status,
            "unpark_epoch": info.unpark_epoch,
            "circuit_reset_at_ms": info.circuit_reset_at_ms,
            "reason": ctx.reason,
            "op_id": ctx.op_id,
        }),
    };
    let committed = ctx
        .store
        .commit_as(ctx.commit_caller, &[pre], &[put_op, trace_op])
        .map_err(|e| {
            let fresh = ctx
                .store
                .node_get(task_id)
                .ok()
                .flatten()
                .map(|n| task_summary_json(&n));
            map_commit_err(e, fresh)
        })?;
    let new_ver = committed
        .nodes
        .first()
        .map_or(node.version + 1, |n| n.version);
    let undo = UndoHint {
        action: ControlAction::ReparkTask.as_str().to_string(),
        label: format!("Re-park {task_id}"),
        endpoint: CONTROL_ENDPOINT.to_string(),
        payload: json!({
            "action": ControlAction::ReparkTask.as_str(),
            "task_id": task_id,
            "expected_version": new_ver,
            "prev_status": info.prev_status,
            "reason": info.prev_parked_reason.as_deref().unwrap_or("re-parked via undo"),
        }),
    };
    let receipt = ProofReceipt {
        op_id: resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
        store_seq: committed.head_seq,
        door: DoorClass::TwoWay,
        actor: ctx.actor.to_string(),
        touched_ids: vec![task_id.to_string()],
        undo: Some(undo),
    };
    let follow_up = ControlFollowUp {
        wake_submit: info.next_status == STATUS_APPROVED,
        wake_promote: info.next_status == STATUS_APPROVED,
        clear_submit_cooldowns: info.next_status == STATUS_APPROVED,
        recheck_suite_id: None,
    };
    Ok((
        ControlResp {
            ok: true,
            action: ControlAction::UnparkTask.as_str().to_string(),
            changed: true,
            receipt,
            detail: json!({
                "task_id": task_id,
                "prev_status": info.prev_status,
                "status": info.next_status,
                "version": new_ver,
                "unpark_epoch": info.unpark_epoch,
                "unpark_at_ms": ctx.now_ms,
                "unpark_by": ctx.actor,
            }),
        },
        follow_up,
    ))
}

fn exec_repark_task(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let task_id = opt_trimmed_str(req.task_id.as_deref())
        .ok_or_else(|| ControlError::bad("repark_task requires non-empty 'task_id'"))?;
    let node = ctx
        .store
        .node_get(task_id)
        .map_err(ControlError::Internal)?
        .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
        .ok_or_else(|| ControlError::NotFound(format!("task '{task_id}' not found")))?;
    if let Some(expected) = req.expected_version {
        if node.version != expected {
            return Err(ControlError::conflict(
                "version_conflict",
                format!(
                    "task '{task_id}' was already modified or claimed (expected version {expected}, current {})",
                    node.version
                ),
                Some(task_summary_json(&node)),
            ));
        }
    }
    let cur_status = task_status_lc(&node);
    let active_lock = ctx
        .store
        .node_get(&format!("lock:{task_id}"))
        .ok()
        .flatten()
        .is_some_and(|l| !l.deleted);
    if is_terminal_task(&node.tags, &node.body)
        || cur_status == "in_progress"
        || active_lock
    {
        return Err(ControlError::conflict(
            "already_claimed",
            format!("task '{task_id}' is already claimed or terminal ('{cur_status}')"),
            Some(task_summary_json(&node)),
        ));
    }
    let target_status = match req
        .prev_status
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(STATUS_APPROVED) => STATUS_APPROVED,
        Some(STATUS_IN_REVIEW) => STATUS_IN_REVIEW,
        Some(STATUS_TODO) => STATUS_TODO,
        _ => STATUS_BLOCKED,
    };
    let park_reason = ctx
        .reason
        .clone()
        .unwrap_or_else(|| "re-parked by operator".to_string());
    let mut new_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| !t.starts_with(TAG_STATUS_PREFIX) && !t.eq_ignore_ascii_case(TAG_PARKED))
        .cloned()
        .collect();
    new_tags.push(format!("{TAG_STATUS_PREFIX}{target_status}"));
    new_tags.push(TAG_PARKED.to_string());
    let new_tags = normalize_tags(new_tags).map_err(ControlError::Internal)?;

    let mut body = node.body.clone();
    let obj = body
        .as_object_mut()
        .ok_or_else(|| ControlError::Internal(format!("task '{task_id}' body is not an object")))?;
    obj.insert("status".into(), Value::String(target_status.to_string()));
    obj.insert("parked".into(), Value::Bool(true));
    obj.insert("parked_reason".into(), Value::String(park_reason.clone()));
    if target_status == STATUS_BLOCKED {
        obj.insert(
            "blocked_kind".into(),
            Value::String(BLOCKED_KIND_PARKED.to_string()),
        );
    }
    obj.insert("updated_at_ms".into(), json!(ctx.now_ms));

    let committed = ctx
        .store
        .commit_as(
            ctx.commit_caller,
            &[Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            }],
            &[
                CommitOp::PutNode {
                    id: Some(node.id.clone()),
                    tags: new_tags,
                    owner: crate::channel::preserved_update_owner(
                        &node.owner,
                        &ctx.commit_caller.principal,
                    ),
                    body,
                },
                CommitOp::EmitEvent {
                    kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
                    actor: ctx.commit_caller.principal.clone(),
                    target: task_id.to_string(),
                    payload: json!({
                        "action": ControlAction::ReparkTask.as_str(),
                        "door": DoorClass::TwoWay.as_str(),
                        "actor": ctx.actor,
                        "task_id": task_id,
                        "status": target_status,
                        "reason": park_reason,
                        "op_id": ctx.op_id,
                    }),
                },
            ],
        )
        .map_err(|e| {
            let fresh = ctx
                .store
                .node_get(task_id)
                .ok()
                .flatten()
                .map(|n| task_summary_json(&n));
            map_commit_err(e, fresh)
        })?;
    let new_ver = committed
        .nodes
        .first()
        .map_or(node.version + 1, |n| n.version);
    Ok((
        ControlResp {
            ok: true,
            action: ControlAction::ReparkTask.as_str().to_string(),
            changed: true,
            receipt: ProofReceipt {
                op_id: resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                store_seq: committed.head_seq,
                door: DoorClass::TwoWay,
                actor: ctx.actor.to_string(),
                touched_ids: vec![task_id.to_string()],
                undo: None,
            },
            detail: json!({
                "task_id": task_id,
                "status": target_status,
                "version": new_ver,
            }),
        },
        ControlFollowUp::default(),
    ))
}

fn validate_explicit_task_ids(
    raw_ids: &[String],
    action_name: &str,
) -> Result<Vec<String>, ControlError> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_ids {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        if id == "*" || id.contains('*') {
            return Err(ControlError::bad(format!(
                "{action_name} requires explicit task_ids[] (wildcards are not permitted)"
            )));
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    if out.is_empty() {
        return Err(ControlError::bad(format!(
            "{action_name} requires a non-empty 'task_ids' array"
        )));
    }
    if out.len() > MAX_BATCH_TASK_IDS {
        return Err(ControlError::bad(format!(
            "{action_name} accepts at most {MAX_BATCH_TASK_IDS} task_ids per call (got {})",
            out.len()
        )));
    }
    Ok(out)
}

fn has_one_way_confirmation(req: &ControlReq) -> bool {
    req.confirmed || opt_trimmed_str(req.confirm_token.as_deref()).is_some()
}

fn exec_unpark_all(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let task_ids = validate_explicit_task_ids(&req.task_ids, "unpark_all")?;
    let door = if task_ids.len() > UNPARK_ALL_ONE_WAY_THRESHOLD {
        if !has_one_way_confirmation(req) {
            return Err(ControlError::InvalidParams {
                code: "confirmation_required",
                message: format!(
                    "unpark_all across {} tasks (> {UNPARK_ALL_ONE_WAY_THRESHOLD}) is a one_way action requiring 'confirmed: true' or 'confirm_token'",
                    task_ids.len()
                ),
                detail: Some(json!({
                    "door": DoorClass::OneWay.as_str(),
                    "threshold": UNPARK_ALL_ONE_WAY_THRESHOLD,
                    "task_count": task_ids.len(),
                    "task_ids": task_ids,
                })),
            });
        }
        DoorClass::OneWay
    } else {
        DoorClass::TwoWay
    };

    let mut results = Vec::with_capacity(task_ids.len());
    let mut touched = Vec::new();
    let mut skipped_held_ids = Vec::new();
    let mut any_approved = false;

    for tid in &task_ids {
        let Some(node) = ctx
            .store
            .node_get(tid)
            .map_err(ControlError::Internal)?
            .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
        else {
            results.push(UnparkItemOutcome {
                task_id: tid.clone(),
                ok: false,
                status: None,
                unpark_epoch: None,
                version: None,
                error: Some(format!("task '{tid}' not found")),
            });
            continue;
        };
        let ledger = ctx.ledger_parked.get(tid.as_str());
        match build_unpark_task_mutation(
            &node,
            ctx.actor,
            ctx.reason.as_deref(),
            ctx.now_ms,
            ledger,
        ) {
            Ok((pre, op, info)) => {
                match ctx.store.commit_as(ctx.commit_caller, &[pre], &[op]) {
                    Ok(res) => {
                        let ver = res.nodes.first().map_or(node.version + 1, |n| n.version);
                        if info.next_status == STATUS_APPROVED {
                            any_approved = true;
                        }
                        touched.push(tid.clone());
                        results.push(UnparkItemOutcome {
                            task_id: tid.clone(),
                            ok: true,
                            status: Some(info.next_status),
                            unpark_epoch: Some(info.unpark_epoch),
                            version: Some(ver),
                            error: None,
                        });
                    }
                    Err(err) => {
                        results.push(UnparkItemOutcome {
                            task_id: tid.clone(),
                            ok: false,
                            status: None,
                            unpark_epoch: None,
                            version: None,
                            error: Some(err.to_string()),
                        });
                    }
                }
            }
            Err(ControlError::Conflict {
                code: "held_external",
                ..
            }) => {
                skipped_held_ids.push(tid.clone());
            }
            Err(err) => {
                results.push(UnparkItemOutcome {
                    task_id: tid.clone(),
                    ok: false,
                    status: None,
                    unpark_epoch: None,
                    version: None,
                    error: Some(err.to_string()),
                });
            }
        }
    }

    let unparked_count = touched.len();
    let skipped_held_count = skipped_held_ids.len();
    let failed_count = results.len().saturating_sub(unparked_count);
    let ev = ctx
        .store
        .emit_event(
            ctx.commit_caller,
            EVENT_TRACE_FLYWHEEL_CONTROL,
            "flywheel:unpark_all",
            Some(json!({
                "action": ControlAction::UnparkAll.as_str(),
                "door": door.as_str(),
                "actor": ctx.actor,
                "requested_ids": task_ids,
                "unparked_ids": touched,
                "unparked_count": unparked_count,
                "skipped_held_ids": skipped_held_ids,
                "skipped_held_count": skipped_held_count,
                "failed_count": failed_count,
                "reason": ctx.reason,
                "op_id": ctx.op_id,
            })),
        )
        .map_err(ControlError::Internal)?;
    let last_seq = ev.seq;

    Ok((
        ControlResp {
            ok: true,
            action: ControlAction::UnparkAll.as_str().to_string(),
            changed: unparked_count > 0,
            receipt: ProofReceipt {
                op_id: resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", last_seq),
                store_seq: last_seq,
                door,
                actor: ctx.actor.to_string(),
                touched_ids: touched,
                undo: None,
            },
            detail: json!({
                "unparked_count": unparked_count,
                "skipped_held_count": skipped_held_count,
                "skipped_held_ids": skipped_held_ids,
                "failed_count": failed_count,
                "results": results,
            }),
        },
        ControlFollowUp {
            wake_submit: any_approved,
            wake_promote: any_approved,
            clear_submit_cooldowns: any_approved,
            recheck_suite_id: None,
        },
    ))
}

fn train_state_owner(host_caller: &Caller, multi_user: bool) -> &str {
    if multi_user {
        return STORE_PRINCIPAL;
    }
    let p = host_caller.principal.trim();
    if p == STORE_PRINCIPAL || p == OWNER_PRINCIPAL {
        p
    } else {
        OWNER_PRINCIPAL
    }
}

#[cfg(test)]
pub(crate) fn load_effective_merge_state(
    store: &dyn StoreBackend,
    primary_id: &str,
) -> Result<(MergeTrainState, u64), ControlError> {
    let multi_user = is_effective_multi_user_backend(store).map_err(ControlError::Internal)?;
    load_effective_merge_state_with_mode(store, primary_id, multi_user)
}

pub(crate) fn load_effective_merge_state_with_mode(
    store: &dyn StoreBackend,
    primary_id: &str,
    multi_user: bool,
) -> Result<(MergeTrainState, u64), ControlError> {
    let node = store.node_get(primary_id).map_err(ControlError::Internal)?;
    let (mut st, ver, primary_updated_at) = match node {
        Some(n) if !n.deleted => (
            serde_json::from_value::<MergeTrainState>(n.body)
                .map_err(|e| ControlError::Internal(format!("decode '{primary_id}': {e}")))?,
            n.version,
            n.updated_at,
        ),
        Some(_) | None => (MergeTrainState::default(), 0, 0),
    };
    // Preserve newer daemon telemetry (`next_batch_seq`, `active_prep`, errors/backoff) from
    // `state:store:*` when primary is `human:owner`, while keeping the higher `control_seq` state.
    let alt_owners: &[&str] = if multi_user {
        &[STORE_PRINCIPAL]
    } else {
        &[STORE_PRINCIPAL, OWNER_PRINCIPAL]
    };
    for &alt_owner in alt_owners {
        let Ok(alt_id) = format_state_node_id(alt_owner, STATE_MERGE_TRAIN_KEY) else {
            continue;
        };
        if alt_id == primary_id {
            continue;
        }
        if let Some(alt) = store
            .node_get(&alt_id)
            .map_err(ControlError::Internal)?
            .filter(|n| !n.deleted)
        {
            if let Ok(mut alt_st) = serde_json::from_value::<MergeTrainState>(alt.body) {
                let max_seq = alt_st.next_batch_seq.max(st.next_batch_seq);
                if ver == 0
                    || alt.updated_at >= primary_updated_at
                    || alt_st.next_batch_seq > st.next_batch_seq
                {
                    alt_st.merge_control_from(&st);
                    alt_st.control_seq = alt_st.control_seq.max(st.control_seq);
                    alt_st.next_batch_seq = max_seq;
                    st = alt_st;
                } else {
                    st.merge_control_from(&alt_st);
                    st.control_seq = st.control_seq.max(alt_st.control_seq);
                    st.next_batch_seq = max_seq;
                }
            }
        }
    }
    Ok((st, ver))
}

#[cfg(test)]
pub(crate) fn load_effective_promote_state(
    store: &dyn StoreBackend,
    primary_id: &str,
) -> Result<(PromoteTrainState, u64), ControlError> {
    let multi_user = is_effective_multi_user_backend(store).map_err(ControlError::Internal)?;
    load_effective_promote_state_with_mode(store, primary_id, multi_user)
}

pub(crate) fn load_effective_promote_state_with_mode(
    store: &dyn StoreBackend,
    primary_id: &str,
    multi_user: bool,
) -> Result<(PromoteTrainState, u64), ControlError> {
    let node = store.node_get(primary_id).map_err(ControlError::Internal)?;
    let (mut st, ver, primary_updated_at) = match node {
        Some(n) if !n.deleted => (
            serde_json::from_value::<PromoteTrainState>(n.body)
                .map_err(|e| ControlError::Internal(format!("decode '{primary_id}': {e}")))?,
            n.version,
            n.updated_at,
        ),
        Some(_) | None => (PromoteTrainState::default(), 0, 0),
    };
    let alt_owners: &[&str] = if multi_user {
        &[STORE_PRINCIPAL]
    } else {
        &[STORE_PRINCIPAL, OWNER_PRINCIPAL]
    };
    for &alt_owner in alt_owners {
        let Ok(alt_id) = format_state_node_id(alt_owner, STATE_PROMOTE_TRAIN_KEY) else {
            continue;
        };
        if alt_id == primary_id {
            continue;
        }
        if let Some(alt) = store
            .node_get(&alt_id)
            .map_err(ControlError::Internal)?
            .filter(|n| !n.deleted)
        {
            if let Ok(mut alt_st) = serde_json::from_value::<PromoteTrainState>(alt.body) {
                let max_seq = alt_st.next_batch_seq.max(st.next_batch_seq);
                let max_bin_at = alt_st
                    .last_binary_promoted_at_ms
                    .max(st.last_binary_promoted_at_ms);
                if ver == 0
                    || alt.updated_at >= primary_updated_at
                    || alt_st.last_promoted_rev > st.last_promoted_rev
                    || alt_st.next_batch_seq > st.next_batch_seq
                {
                    alt_st.merge_control_from(&st);
                    alt_st.control_seq = alt_st.control_seq.max(st.control_seq);
                    alt_st.next_batch_seq = max_seq;
                    alt_st.last_binary_promoted_at_ms = max_bin_at;
                    st = alt_st;
                } else {
                    st.merge_control_from(&alt_st);
                    st.control_seq = st.control_seq.max(alt_st.control_seq);
                    st.next_batch_seq = max_seq;
                    st.last_binary_promoted_at_ms = max_bin_at;
                }
            }
        }
    }
    Ok((st, ver))
}

fn exec_train_control(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let lane = req.lane.ok_or_else(|| {
        ControlError::bad(format!(
            "{} requires 'lane' ('submit' | 'promote' | 'both')",
            req.action.as_str()
        ))
    })?;
    if req.override_culprit_rev.is_some() && req.action != ControlAction::KickTrain {
        return Err(ControlError::bad(
            "override_culprit_rev is only valid for action 'kick_train'",
        ));
    }
    if let Some(rev) = req.override_culprit_rev {
        if rev == 0 {
            return Err(ControlError::bad("override_culprit_rev must be > 0"));
        }
        if !lane.includes_promote() {
            return Err(ControlError::bad(
                "override_culprit_rev applies only to lane 'promote' or 'both'",
            ));
        }
        if ctx.reason.is_none() {
            return Err(ControlError::bad(
                "kick_train with override_culprit_rev requires a non-empty 'reason'",
            ));
        }
    }
    if req.expected_version.is_some() && lane == TrainLane::Both {
        return Err(ControlError::bad(
            "expected_version cannot be combined with lane 'both' (specify 'submit' or 'promote')",
        ));
    }

    let multi_user = is_effective_multi_user_backend(ctx.store).map_err(ControlError::Internal)?;
    let state_owner = train_state_owner(ctx.host_caller, multi_user);
    // State nodes `state:<owner>:*` require the matching namespace owner or internal `"store"`
    // under `check_state_namespace`; `ctx.actor` has already been verified as human and is recorded
    // verbatim in `paused_by`, `trace.flywheel_control`, and `receipt.actor`.
    let state_caller = if ctx.commit_caller.principal == state_owner {
        ctx.commit_caller.clone()
    } else if ctx.host_caller.principal == state_owner
        || ctx.host_caller.principal == STORE_PRINCIPAL
    {
        ctx.host_caller.clone()
    } else {
        Caller::store()
    };
    let tags = normalize_tags(["state", "flywheel"]).map_err(ControlError::Internal)?;

    let mut preconds = Vec::new();
    let mut ops = Vec::new();
    let mut touched = Vec::new();
    let mut changed = false;
    let mut follow_up = ControlFollowUp::default();
    let mut submit_summary = Value::Null;
    let mut promote_summary = Value::Null;

    let door = if req.action == ControlAction::KickTrain && req.override_culprit_rev.is_some() {
        DoorClass::OneWay
    } else {
        DoorClass::TwoWay
    };

    if lane.includes_submit() {
        let id = format_state_node_id(state_owner, STATE_MERGE_TRAIN_KEY)
            .map_err(ControlError::Internal)?;
        let (mut st, ver) = load_effective_merge_state_with_mode(ctx.store, &id, multi_user)?;
        if let Some(expected) = req.expected_version {
            if ver != expected {
                return Err(ControlError::conflict(
                    "version_conflict",
                    format!(
                        "submit train state version conflict: expected {expected}, current {ver}"
                    ),
                    Some(json!({
                        "state_id": id,
                        "version": ver,
                        "paused": st.paused,
                        "pause_reason": st.pause_reason,
                        "paused_by": st.paused_by,
                        "backoff_until_ms": st.backoff_until_ms,
                    })),
                ));
            }
        }
        match req.action {
            ControlAction::PauseTrain => {
                let delta = !st.paused
                    || st.pause_reason != ctx.reason
                    || st.paused_by.as_deref() != Some(ctx.actor);
                changed |= delta;
                st.paused = true;
                st.pause_reason = ctx.reason.clone();
                st.paused_by = Some(ctx.actor.to_string());
                st.paused_at_ms = Some(ctx.now_ms);
            }
            ControlAction::ResumeTrain => {
                changed |= st.paused;
                st.paused = false;
                st.pause_reason = None;
                st.paused_by = None;
                st.paused_at_ms = None;
                follow_up.wake_submit = true;
            }
            ControlAction::KickTrain => {
                if st.paused {
                    return Err(ControlError::conflict(
                        "lane_paused",
                        "submit lane is paused; resume_train before kick_train",
                        Some(json!({
                            "lane": "submit",
                            "version": ver,
                            "paused": true,
                            "pause_reason": st.pause_reason,
                            "paused_by": st.paused_by,
                        })),
                    ));
                }
                changed = true;
                st.backoff_until_ms = None;
                let next_kick = st
                    .kick_requested_at_ms
                    .map_or(ctx.now_ms, |prev| ctx.now_ms.max(prev.saturating_add(1)));
                st.kick_requested_at_ms = Some(next_kick);
                follow_up.wake_submit = true;
                follow_up.clear_submit_cooldowns = true;
            }
            _ => unreachable!(),
        }
        st.control_seq = st.control_seq.saturating_add(1);
        st.updated_at_ms = ctx.now_ms;
        submit_summary = json!({
            "state_id": id,
            "paused": st.paused,
            "pause_reason": st.pause_reason,
            "paused_by": st.paused_by,
            "paused_at_ms": st.paused_at_ms,
            "kick_requested_at_ms": st.kick_requested_at_ms,
            "backoff_until_ms": st.backoff_until_ms,
            "control_seq": st.control_seq,
        });
        let body = serde_json::to_value(&st)
            .map_err(|e| ControlError::Internal(format!("encode merge_train state: {e}")))?;
        preconds.push(Precondition::NodeVersion {
            id: id.clone(),
            expected: ver,
        });
        ops.push(CommitOp::PutNode {
            id: Some(id.clone()),
            tags: tags.clone(),
            owner: state_owner.to_string(),
            body,
        });
        touched.push(id);
    }

    if lane.includes_promote() {
        let id = format_state_node_id(state_owner, STATE_PROMOTE_TRAIN_KEY)
            .map_err(ControlError::Internal)?;
        let (mut st, ver) = load_effective_promote_state_with_mode(ctx.store, &id, multi_user)?;
        if let Some(expected) = req.expected_version {
            if ver != expected {
                return Err(ControlError::conflict(
                    "version_conflict",
                    format!(
                        "promote train state version conflict: expected {expected}, current {ver}"
                    ),
                    Some(json!({
                        "state_id": id,
                        "version": ver,
                        "paused": st.paused,
                        "pause_reason": st.pause_reason,
                        "paused_by": st.paused_by,
                        "blocked_culprit_rev": st.blocked_culprit_cl,
                    })),
                ));
            }
        }
        match req.action {
            ControlAction::PauseTrain => {
                let delta = !st.paused
                    || st.pause_reason != ctx.reason
                    || st.paused_by.as_deref() != Some(ctx.actor);
                changed |= delta;
                st.paused = true;
                st.pause_reason = ctx.reason.clone();
                st.paused_by = Some(ctx.actor.to_string());
                st.paused_at_ms = Some(ctx.now_ms);
            }
            ControlAction::ResumeTrain => {
                changed |= st.paused;
                st.paused = false;
                st.pause_reason = None;
                st.paused_by = None;
                st.paused_at_ms = None;
                follow_up.wake_promote = true;
            }
            ControlAction::KickTrain => {
                if st.paused {
                    return Err(ControlError::conflict(
                        "lane_paused",
                        "promote lane is paused; resume_train before kick_train",
                        Some(json!({
                            "lane": "promote",
                            "version": ver,
                            "paused": true,
                            "pause_reason": st.pause_reason,
                            "paused_by": st.paused_by,
                        })),
                    ));
                }
                if let Some(override_rev) = req.override_culprit_rev {
                    if st.blocked_culprit_cl != Some(override_rev) {
                        return Err(ControlError::conflict(
                            "culprit_mismatch",
                            format!(
                                "override_culprit_rev {override_rev} does not match active blocked_culprit_rev ({:?})",
                                st.blocked_culprit_cl
                            ),
                            Some(json!({
                                "lane": "promote",
                                "version": ver,
                                "blocked_culprit_rev": st.blocked_culprit_cl,
                            })),
                        ));
                    }
                    st.clear_blocked_culprit();
                    st.failed_revs.remove(&override_rev);
                    st.overridden_culprit_rev = Some(override_rev);
                    st.override_culprit_seq = st.control_seq.saturating_add(1);
                }
                changed = true;
                let next_kick = st
                    .kick_requested_at_ms
                    .map_or(ctx.now_ms, |prev| ctx.now_ms.max(prev.saturating_add(1)));
                st.kick_requested_at_ms = Some(next_kick);
                follow_up.wake_promote = true;
            }
            _ => unreachable!(),
        }
        st.control_seq = st.control_seq.saturating_add(1);
        st.updated_at_ms = ctx.now_ms;
        promote_summary = json!({
            "state_id": id,
            "paused": st.paused,
            "pause_reason": st.pause_reason,
            "paused_by": st.paused_by,
            "paused_at_ms": st.paused_at_ms,
            "kick_requested_at_ms": st.kick_requested_at_ms,
            "blocked_culprit_rev": st.blocked_culprit_cl,
            "overridden_culprit_rev": st.overridden_culprit_rev,
            "control_seq": st.control_seq,
        });
        let body = serde_json::to_value(&st)
            .map_err(|e| ControlError::Internal(format!("encode promote_train state: {e}")))?;
        preconds.push(Precondition::NodeVersion {
            id: id.clone(),
            expected: ver,
        });
        ops.push(CommitOp::PutNode {
            id: Some(id.clone()),
            tags: tags.clone(),
            owner: state_owner.to_string(),
            body,
        });
        touched.push(id);
    }

    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
        actor: state_caller.principal.clone(),
        target: format!("flywheel:train:{}", lane.as_str()),
        payload: json!({
            "action": req.action.as_str(),
            "lane": lane.as_str(),
            "door": door.as_str(),
            "actor": ctx.actor,
            "reason": ctx.reason,
            "override_culprit_rev": req.override_culprit_rev,
            "op_id": ctx.op_id,
        }),
    });

    let committed = ctx
        .store
        .commit_as(&state_caller, &preconds, &ops)
        .map_err(|e| map_commit_err(e, None))?;

    for node in &committed.nodes {
        if node.id.ends_with(STATE_MERGE_TRAIN_KEY) {
            if let Some(obj) = submit_summary.as_object_mut() {
                obj.insert("version".into(), json!(node.version));
            }
        } else if node.id.ends_with(STATE_PROMOTE_TRAIN_KEY) {
            if let Some(obj) = promote_summary.as_object_mut() {
                obj.insert("version".into(), json!(node.version));
            }
        }
    }

    let undo = match req.action {
        ControlAction::PauseTrain => Some(UndoHint {
            action: ControlAction::ResumeTrain.as_str().to_string(),
            label: format!("Resume {} lane", lane.as_str()),
            endpoint: CONTROL_ENDPOINT.to_string(),
            payload: json!({
                "action": ControlAction::ResumeTrain.as_str(),
                "lane": lane.as_str(),
            }),
        }),
        ControlAction::ResumeTrain => Some(UndoHint {
            action: ControlAction::PauseTrain.as_str().to_string(),
            label: format!("Pause {} lane", lane.as_str()),
            endpoint: CONTROL_ENDPOINT.to_string(),
            payload: json!({
                "action": ControlAction::PauseTrain.as_str(),
                "lane": lane.as_str(),
                "reason": ctx.reason,
            }),
        }),
        ControlAction::KickTrain => None,
        _ => unreachable!(),
    };

    let mut detail = json!({ "lane": lane.as_str() });
    if let Some(obj) = detail.as_object_mut() {
        if !submit_summary.is_null() {
            obj.insert("submit_lane".into(), submit_summary);
        }
        if !promote_summary.is_null() {
            obj.insert("promote_lane".into(), promote_summary);
        }
        if let Some(rev) = req.override_culprit_rev {
            obj.insert("overridden_culprit_rev".into(), json!(rev));
        }
    }

    Ok((
        ControlResp {
            ok: true,
            action: req.action.as_str().to_string(),
            changed,
            receipt: ProofReceipt {
                op_id: resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                store_seq: committed.head_seq,
                door,
                actor: ctx.actor.to_string(),
                touched_ids: touched,
                undo,
            },
            detail,
        },
        follow_up,
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[cfg(test)]
    use impromptu_store::Store;
    use impromptu_store::{
        in_memory_store, ColSpec, ColType, CommitMeta, CommitResult, SqlVal, StoreBackend,
        StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Default)]
    pub(crate) struct GuardedReadCounts {
        pub(crate) human_state_reads: Arc<AtomicUsize>,
        pub(crate) human_state_writes: AtomicUsize,
        pub(crate) members_queries: AtomicUsize,
        pub(crate) ddl_calls: AtomicUsize,
    }

    impl GuardedReadCounts {
        pub(crate) fn reset(&self) {
            self.human_state_reads.store(0, Ordering::SeqCst);
            self.human_state_writes.store(0, Ordering::SeqCst);
            self.members_queries.store(0, Ordering::SeqCst);
            self.ddl_calls.store(0, Ordering::SeqCst);
        }
    }

    pub(crate) struct GuardedNodeReadBackend {
        inner: Arc<dyn StoreBackend>,
        deny_human_state: bool,
        deny_members_query: Arc<AtomicBool>,
        fail_ids: Vec<String>,
        counts: Arc<GuardedReadCounts>,
    }

    impl GuardedNodeReadBackend {
        pub(crate) fn wrap(
            store: &Store,
            deny_human_state: bool,
            fail_ids: &[&str],
        ) -> (Store, Arc<AtomicUsize>) {
            let (wrapped, counts, _) =
                Self::wrap_tracked(store, deny_human_state, fail_ids, false, false);
            (wrapped, Arc::clone(&counts.human_state_reads))
        }

        pub(crate) fn wrap_tracked(
            store: &Store,
            deny_human_state: bool,
            fail_ids: &[&str],
            deny_members_query: bool,
            unhooked: bool,
        ) -> (Store, Arc<GuardedReadCounts>, Arc<AtomicBool>) {
            let counts = Arc::new(GuardedReadCounts::default());
            let deny_flag = Arc::new(AtomicBool::new(deny_members_query));
            let backend: Arc<dyn StoreBackend> = Arc::new(Self {
                inner: Arc::clone(store.backend()),
                deny_human_state,
                deny_members_query: Arc::clone(&deny_flag),
                fail_ids: fail_ids.iter().map(|s| (*s).to_string()).collect(),
                counts: Arc::clone(&counts),
            });
            let wrapped = if unhooked {
                Store::from_backend_unhooked(backend)
            } else {
                Store::from_backend(backend)
            };
            (wrapped, counts, deny_flag)
        }

        fn check_members_query(&self, table: &str, req: &StoreRead) -> Result<(), String> {
            if table.eq_ignore_ascii_case("store_members")
                && matches!(req, StoreRead::TableQuery { .. })
            {
                self.counts.members_queries.fetch_add(1, Ordering::SeqCst);
                if self.deny_members_query.load(Ordering::SeqCst) {
                    return Err("E_PERMISSION_DENIED: permission denied".into());
                }
            }
            Ok(())
        }

        fn record_ops(&self, ops: &[CommitOp]) {
            for op in ops {
                let touches_human_state = match op {
                    CommitOp::PutNode { id: Some(id), .. } | CommitOp::DeleteNode { id, .. } => {
                        id.starts_with("state:human:")
                    }
                    _ => false,
                };
                if touches_human_state {
                    self.counts.human_state_writes.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    impl StoreBackend for GuardedNodeReadBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.counts.ddl_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.counts.ddl_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.record_ops(ops);
            self.inner.commit(preconditions, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.record_ops(ops);
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Node { id } => {
                    if id.starts_with("state:human:") {
                        self.counts.human_state_reads.fetch_add(1, Ordering::SeqCst);
                        if self.deny_human_state {
                            return Err("E_PERMISSION_DENIED: permission denied".into());
                        }
                    }
                    if self.fail_ids.iter().any(|bad| bad == id) {
                        return Err("E_PERMISSION_DENIED: permission denied".into());
                    }
                }
                StoreRead::TableQuery { table, .. } => {
                    self.check_members_query(table, &req)?;
                }
                _ => {}
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.check_members_query(&spec.name, &req)?;
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    pub(crate) fn ensure_store_members_table(store: &Store) {
        store
            .backend()
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: vec![],
                versioned: true,
            })
            .expect("ensure store_members");
    }

    pub(crate) fn put_store_member(store: &Store, principal: &str, role: &str, status: &str) {
        ensure_store_members_table(store);
        store
            .backend()
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .expect("seed store_members row");
    }

    fn pause_train_req(lane: TrainLane) -> ControlReq {
        ControlReq {
            action: ControlAction::PauseTrain,
            task_id: None,
            task_ids: Vec::new(),
            expected_version: None,
            lane: Some(lane),
            override_culprit_rev: None,
            unpark_canary_tasks: false,
            dry_run: None,
            suite_id: None,
            restore: false,
            prev_status: None,
            reason: Some("maintenance".into()),
            confirmed: false,
            confirm_token: None,
            client_op_id: None,
            caller_principal: None,
            store_path: None,
            http_envelope: false,
        }
    }

    #[test]
    fn multi_user_train_state_loads_skip_human_owner_reads() {
        let backing = in_memory_store();
        backing.set_multi_user(true).expect("set multi_user");
        let (store, human_reads) = GuardedNodeReadBackend::wrap(&backing, true, &[]);

        let merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let promote_id = format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();

        let (m0, mv0) = load_effective_merge_state(store.as_hooked_backend().as_ref(), &merge_id).expect("absent merge state");
        let (p0, pv0) =
            load_effective_promote_state(store.as_hooked_backend().as_ref(), &promote_id).expect("absent promote state");
        assert_eq!(mv0, 0);
        assert_eq!(pv0, 0);
        assert!(!m0.paused);
        assert!(!p0.paused);
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);

        let merge_body = serde_json::to_value(MergeTrainState {
            paused: true,
            next_batch_seq: 7,
            ..MergeTrainState::default()
        })
        .unwrap();
        let promote_body = serde_json::to_value(PromoteTrainState {
            paused: true,
            last_promoted_rev: 42,
            ..PromoteTrainState::default()
        })
        .unwrap();
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(merge_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: merge_body,
                    },
                    CommitOp::PutNode {
                        id: Some(promote_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: promote_body,
                    },
                ],
            )
            .expect("seed store train states");

        let (m1, mv1) =
            load_effective_merge_state(store.as_hooked_backend().as_ref(), &merge_id).expect("populated merge state");
        let (p1, pv1) =
            load_effective_promote_state(store.as_hooked_backend().as_ref(), &promote_id).expect("populated promote state");
        assert_eq!(mv1, 1);
        assert_eq!(pv1, 1);
        assert!(m1.paused);
        assert_eq!(m1.next_batch_seq, 7);
        assert!(p1.paused);
        assert_eq!(p1.last_promoted_rev, 42);
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn multi_user_pause_train_targets_store_namespace_only() {
        assert_eq!(train_state_owner(&Caller::new("human:alice"), true), STORE_PRINCIPAL);
        assert_eq!(train_state_owner(&Caller::store(), true), STORE_PRINCIPAL);
        assert_eq!(train_state_owner(&Caller::new(OWNER_PRINCIPAL), true), STORE_PRINCIPAL);
        assert_eq!(train_state_owner(&Caller::new("human:alice"), false), OWNER_PRINCIPAL);
        assert_eq!(train_state_owner(&Caller::store(), false), STORE_PRINCIPAL);
        assert_eq!(train_state_owner(&Caller::new(OWNER_PRINCIPAL), false), OWNER_PRINCIPAL);

        let backing = in_memory_store();
        backing.set_multi_user(true).expect("set multi_user");
        let (store, human_reads) = GuardedNodeReadBackend::wrap(&backing, true, &[]);

        let cfg = FlywheelConfig::default();
        let ledger = BTreeMap::new();
        let req = pause_train_req(TrainLane::Both);
        let (resp, _) = handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &Caller::new("human:alice"),
            false,
            &cfg,
            &req,
            &ledger,
        )
        .expect("pause_train should target state:store:* in multi-user");
        assert!(resp.ok);
        let merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let promote_id = format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        assert_eq!(resp.receipt.touched_ids, vec![merge_id.clone(), promote_id.clone()]);
        assert_eq!(human_reads.load(Ordering::SeqCst), 0);
        assert!(backing.node_get(&merge_id).unwrap().is_some());
        assert!(backing.node_get(&promote_id).unwrap().is_some());
        let owner_merge_id = format_state_node_id(OWNER_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        assert!(backing.node_get(&owner_merge_id).unwrap().is_none());
    }

    #[test]
    fn single_user_train_state_merges_legacy_owner_and_store_nodes() {
        let backing = in_memory_store();
        let owner_merge_id = format_state_node_id(OWNER_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let owner_promote_id =
            format_state_node_id(OWNER_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();

        backing
            .commit_as(
                &Caller::new(OWNER_PRINCIPAL),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(owner_merge_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: true,
                            control_seq: 3,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_promote_id.clone()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: true,
                            control_seq: 2,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                ],
            )
            .expect("seed owner states");
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(store_merge_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            next_batch_seq: 9,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(store_promote_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            last_promoted_rev: 99,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                ],
            )
            .expect("seed store states");

        let (m, mv) = load_effective_merge_state(backing.as_hooked_backend().as_ref(), &owner_merge_id).unwrap();
        assert_eq!(mv, 1);
        assert!(m.paused);
        assert_eq!(m.next_batch_seq, 9);

        let (p, pv) = load_effective_promote_state(backing.as_hooked_backend().as_ref(), &owner_promote_id).unwrap();
        assert_eq!(pv, 1);
        assert!(p.paused);
        assert_eq!(p.last_promoted_rev, 99);
    }

    #[test]
    fn train_state_loads_fail_closed_on_meta_or_store_state_errors() {
        let backing = in_memory_store();
        backing.set_multi_user(true).expect("set multi_user");
        let merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let promote_id = format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();

        let (meta_denied, _) = GuardedNodeReadBackend::wrap(&backing, false, &["store:meta"]);
        let err_m = load_effective_merge_state(meta_denied.as_hooked_backend().as_ref(), &merge_id).unwrap_err();
        assert!(err_m.to_string().contains("E_PERMISSION_DENIED"), "{err_m}");
        let err_p = load_effective_promote_state(meta_denied.as_hooked_backend().as_ref(), &promote_id).unwrap_err();
        assert!(err_p.to_string().contains("E_PERMISSION_DENIED"), "{err_p}");
        let err_ctrl = handle_control_rpc(
            meta_denied.as_hooked_backend().as_ref(),
            &Caller::new("human:alice"),
            false,
            &FlywheelConfig::default(),
            &pause_train_req(TrainLane::Submit),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(err_ctrl.to_string().contains("E_PERMISSION_DENIED"), "{err_ctrl}");

        let (state_denied, _) =
            GuardedNodeReadBackend::wrap(&backing, true, &[&merge_id, &promote_id]);
        let err_ms = load_effective_merge_state(state_denied.as_hooked_backend().as_ref(), &merge_id).unwrap_err();
        assert!(err_ms.to_string().contains("E_PERMISSION_DENIED"), "{err_ms}");
        let err_ps = load_effective_promote_state(state_denied.as_hooked_backend().as_ref(), &promote_id).unwrap_err();
        assert!(err_ps.to_string().contains("E_PERMISSION_DENIED"), "{err_ps}");
    }

    fn dispatch_req(action: ControlAction) -> ControlReq {
        let mut req = pause_train_req(TrainLane::Submit);
        req.action = action;
        req.lane = None;
        req
    }

    fn seed_owner_and_store_control_fixtures(backing: &Store) {
        let owner_pause_id =
            format_state_node_id(OWNER_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY).unwrap();
        let owner_merge_id = format_state_node_id(OWNER_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let owner_promote_id =
            format_state_node_id(OWNER_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let owner_ledger_id =
            format_state_node_id(OWNER_PRINCIPAL, DEFAULT_DISPATCH_STATE_KEY).unwrap();
        backing
            .commit_as(
                &Caller::new(OWNER_PRINCIPAL),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(owner_pause_id),
                        tags: vec!["state".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: json!({ "paused": true, "reason": "legacy-owner" }),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_merge_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: true,
                            next_batch_seq: 99,
                            control_seq: 50,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_promote_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: true,
                            last_promoted_rev: 999,
                            control_seq: 40,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(owner_ledger_id),
                        tags: vec!["state".into()],
                        owner: OWNER_PRINCIPAL.into(),
                        body: json!({
                            "tasks": {
                                "t-owner": {
                                    "parked": true,
                                    "consumed_circuit_reset_ms": 500,
                                    "last_unpark_epoch": 9
                                },
                                "t-shared": {
                                    "parked": true,
                                    "consumed_circuit_reset_ms": 800,
                                    "last_unpark_epoch": 7
                                }
                            }
                        }),
                    },
                ],
            )
            .expect("seed owner control fixtures");

        let store_merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let store_ledger_id =
            format_state_node_id(STORE_PRINCIPAL, DEFAULT_DISPATCH_STATE_KEY).unwrap();
        backing
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(store_merge_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(MergeTrainState {
                            paused: false,
                            next_batch_seq: 7,
                            control_seq: 1,
                            ..MergeTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(store_promote_id),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: serde_json::to_value(PromoteTrainState {
                            paused: false,
                            last_promoted_rev: 42,
                            control_seq: 1,
                            ..PromoteTrainState::default()
                        })
                        .unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some(store_ledger_id),
                        tags: vec!["state".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({
                            "tasks": {
                                "t-store": {
                                    "parked": true,
                                    "consumed_circuit_reset_ms": 100,
                                    "last_unpark_epoch": 2
                                },
                                "t-shared": {
                                    "parked": false,
                                    "consumed_circuit_reset_ms": 200,
                                    "last_unpark_epoch": 3
                                }
                            }
                        }),
                    },
                ],
            )
            .expect("seed store control fixtures");
    }

    fn expected_store_only_ledger() -> BTreeMap<String, LedgerParkSnapshot> {
        BTreeMap::from([
            (
                "t-shared".into(),
                LedgerParkSnapshot {
                    parked: false,
                    consumed_circuit_reset_ms: Some(200),
                    last_unpark_epoch: 3,
                },
            ),
            (
                "t-store".into(),
                LedgerParkSnapshot {
                    parked: true,
                    consumed_circuit_reset_ms: Some(100),
                    last_unpark_epoch: 2,
                },
            ),
        ])
    }

    #[test]
    fn store_members_only_control_and_ledger_skip_human_owner_and_probe_once() {
        let backing = in_memory_store();
        seed_owner_and_store_control_fixtures(&backing);
        put_store_member(&backing, "human:alice", "owner", "active");
        assert_eq!(backing.is_multi_user(), Ok(false));

        let owner_pause_id =
            format_state_node_id(OWNER_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY).unwrap();
        let owner_merge_id = format_state_node_id(OWNER_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let owner_promote_id =
            format_state_node_id(OWNER_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let store_merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();

        let (store, counts, _) =
            GuardedNodeReadBackend::wrap_tracked(&backing, true, &[], false, false);

        counts.reset();
        let (m, mv) = load_effective_merge_state(store.as_hooked_backend().as_ref(), &store_merge_id).unwrap();
        assert_eq!((mv, m.paused, m.next_batch_seq, m.control_seq), (1, false, 7, 1));
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);

        counts.reset();
        let (p, pv) = load_effective_promote_state(store.as_hooked_backend().as_ref(), &store_promote_id).unwrap();
        assert_eq!((pv, p.paused, p.last_promoted_rev, p.control_seq), (1, false, 42, 1));
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);

        counts.reset();
        let ledger = load_ledger_park_snapshots(store.as_hooked_backend().as_ref());
        assert_eq!(ledger, expected_store_only_ledger());
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);

        let cfg = FlywheelConfig::default();
        let alice = Caller::new("human:alice");

        counts.reset();
        let (train_resp, _) = handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &alice,
            false,
            &cfg,
            &pause_train_req(TrainLane::Both),
            &ledger,
        )
        .expect("pause_train both on store_members-only store");
        assert!(train_resp.ok);
        assert_eq!(
            train_resp.receipt.touched_ids,
            vec![store_merge_id.clone(), store_promote_id.clone()]
        );
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_writes.load(Ordering::SeqCst), 0);
        assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);

        let sm = backing.node_get(&store_merge_id).unwrap().unwrap();
        assert_eq!(sm.version, 2);
        assert_eq!(sm.body["paused"], true);
        assert_eq!(sm.body["next_batch_seq"], 7);
        assert_eq!(sm.body["control_seq"], 2);
        let sp = backing.node_get(&store_promote_id).unwrap().unwrap();
        assert_eq!(sp.version, 2);
        assert_eq!(sp.body["paused"], true);
        assert_eq!(sp.body["last_promoted_rev"], 42);
        assert_eq!(sp.body["control_seq"], 2);
        assert_eq!(backing.node_get(&owner_merge_id).unwrap().unwrap().version, 1);
        assert_eq!(backing.node_get(&owner_promote_id).unwrap().unwrap().version, 1);

        // Dispatch control on an unhooked handle (and then hooked) must neither read nor delete
        // legacy `state:human:owner:swarm.task_dispatch.pause`.
        let (unhooked, ucounts, _) =
            GuardedNodeReadBackend::wrap_tracked(&backing, true, &[], false, true);
        let (resume_resp, _) = handle_control_rpc(
            unhooked.as_hooked_backend().as_ref(),
            &alice,
            false,
            &cfg,
            &dispatch_req(ControlAction::ResumeDispatch),
            &ledger,
        )
        .expect("resume_dispatch on store_members-only unhooked store");
        assert!(resume_resp.ok);
        assert!(!resume_resp.changed, "must ignore legacy owner pause");
        assert_eq!(ucounts.members_queries.load(Ordering::SeqCst), 1);
        assert_eq!(ucounts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(ucounts.human_state_writes.load(Ordering::SeqCst), 0);
        assert_eq!(ucounts.ddl_calls.load(Ordering::SeqCst), 0);

        counts.reset();
        let (pause_resp, _) = handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &alice,
            false,
            &cfg,
            &dispatch_req(ControlAction::PauseDispatch),
            &ledger,
        )
        .expect("pause_dispatch on store_members-only hooked store");
        assert!(pause_resp.ok && pause_resp.changed);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 1);
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_writes.load(Ordering::SeqCst), 0);
        let policy = backing.node_get(POLICY_TASK_DISPATCH_PAUSE_ID).unwrap().unwrap();
        assert_eq!(policy.body["paused"], true);
        let legacy = backing.node_get(&owner_pause_id).unwrap().unwrap();
        assert!(!legacy.deleted);
        assert_eq!(legacy.version, 1);
        assert_eq!(legacy.body["reason"], "legacy-owner");
    }

    #[test]
    fn control_and_ledger_fail_closed_on_restricted_store_members_and_short_circuit_on_meta() {
        let backing = in_memory_store();
        seed_owner_and_store_control_fixtures(&backing);
        let store_merge_id = format_state_node_id(STORE_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let store_promote_id =
            format_state_node_id(STORE_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let cfg = FlywheelConfig::default();
        let alice = Caller::new("human:alice");
        let empty_ledger = BTreeMap::new();

        // Leave `deny_human_state = false` so any accidental read is caught by the counter and
        // cannot mask a missing `store_members` error.
        let (denied, counts, _) =
            GuardedNodeReadBackend::wrap_tracked(&backing, false, &[], true, true);
        for err in [
            load_effective_merge_state(denied.as_hooked_backend().as_ref(), &store_merge_id).unwrap_err(),
            load_effective_promote_state(denied.as_hooked_backend().as_ref(), &store_promote_id).unwrap_err(),
            handle_control_rpc(
                denied.as_hooked_backend().as_ref(),
                &alice,
                false,
                &cfg,
                &pause_train_req(TrainLane::Both),
                &empty_ledger,
            )
            .unwrap_err(),
            handle_control_rpc(
                denied.as_hooked_backend().as_ref(),
                &alice,
                false,
                &cfg,
                &dispatch_req(ControlAction::PauseDispatch),
                &empty_ledger,
            )
            .unwrap_err(),
        ] {
            assert!(err.to_string().contains("E_PERMISSION_DENIED"), "{err}");
        }
        assert_eq!(load_ledger_park_snapshots(denied.as_hooked_backend().as_ref()), expected_store_only_ledger());
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_writes.load(Ordering::SeqCst), 0);
        assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);
        assert!(backing.node_get(POLICY_TASK_DISPATCH_PAUSE_ID).unwrap().is_none());

        let (meta_denied, meta_counts, _) =
            GuardedNodeReadBackend::wrap_tracked(&backing, false, &["store:meta"], false, true);
        assert_eq!(load_ledger_park_snapshots(meta_denied.as_hooked_backend().as_ref()), expected_store_only_ledger());
        assert_eq!(meta_counts.human_state_reads.load(Ordering::SeqCst), 0);

        // `store:meta` MultiUser short-circuits without querying `store_members`.
        backing.set_multi_user(true).unwrap();
        counts.reset();
        assert_eq!(load_effective_merge_state(denied.as_hooked_backend().as_ref(), &store_merge_id).unwrap().0.next_batch_seq, 7);
        assert_eq!(
            load_effective_promote_state(denied.as_hooked_backend().as_ref(), &store_promote_id).unwrap().0.last_promoted_rev,
            42
        );
        assert_eq!(load_ledger_park_snapshots(denied.as_hooked_backend().as_ref()), expected_store_only_ledger());
        let (train_resp, _) = handle_control_rpc(
            denied.as_hooked_backend().as_ref(),
            &alice,
            false,
            &cfg,
            &pause_train_req(TrainLane::Both),
            &empty_ledger,
        )
        .unwrap();
        assert_eq!(train_resp.receipt.touched_ids, vec![store_merge_id, store_promote_id]);
        let (disp_resp, _) = handle_control_rpc(
            denied.as_hooked_backend().as_ref(),
            &alice,
            false,
            &cfg,
            &dispatch_req(ControlAction::PauseDispatch),
            &empty_ledger,
        )
        .unwrap();
        assert!(disp_resp.ok);
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.human_state_writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn single_user_control_and_ledger_parity_absent_and_empty_store_members() {
        let expected_merged = BTreeMap::from([
            (
                "t-owner".into(),
                LedgerParkSnapshot {
                    parked: true,
                    consumed_circuit_reset_ms: Some(500),
                    last_unpark_epoch: 9,
                },
            ),
            (
                "t-shared".into(),
                LedgerParkSnapshot {
                    parked: true,
                    consumed_circuit_reset_ms: Some(800),
                    last_unpark_epoch: 7,
                },
            ),
            (
                "t-store".into(),
                LedgerParkSnapshot {
                    parked: true,
                    consumed_circuit_reset_ms: Some(100),
                    last_unpark_epoch: 2,
                },
            ),
        ]);
        let owner_pause_id =
            format_state_node_id(OWNER_PRINCIPAL, DEFAULT_DISPATCH_PAUSE_KEY).unwrap();
        let owner_merge_id = format_state_node_id(OWNER_PRINCIPAL, STATE_MERGE_TRAIN_KEY).unwrap();
        let owner_promote_id =
            format_state_node_id(OWNER_PRINCIPAL, STATE_PROMOTE_TRAIN_KEY).unwrap();
        let cfg = FlywheelConfig::default();

        for (create_empty, caller_id) in [(false, OWNER_PRINCIPAL), (true, "human:alice")] {
            let backing = in_memory_store();
            seed_owner_and_store_control_fixtures(&backing);
            if create_empty {
                ensure_store_members_table(&backing);
            }
            let (store, counts, _) =
                GuardedNodeReadBackend::wrap_tracked(&backing, false, &[], false, false);
            let caller = Caller::new(caller_id);

            let ledger = load_ledger_park_snapshots(store.as_hooked_backend().as_ref());
            assert_eq!(ledger, expected_merged, "create_empty={create_empty}");

            let (train_resp, _) = handle_control_rpc(
                store.as_hooked_backend().as_ref(),
                &caller,
                false,
                &cfg,
                &pause_train_req(TrainLane::Both),
                &ledger,
            )
            .unwrap();
            assert_eq!(
                train_resp.receipt.touched_ids,
                vec![owner_merge_id.clone(), owner_promote_id.clone()]
            );
            assert_eq!(backing.node_get(&owner_merge_id).unwrap().unwrap().version, 2);
            assert_eq!(backing.node_get(&owner_promote_id).unwrap().unwrap().version, 2);

            let (resume_resp, _) = handle_control_rpc(
                store.as_hooked_backend().as_ref(),
                &caller,
                false,
                &cfg,
                &dispatch_req(ControlAction::ResumeDispatch),
                &ledger,
            )
            .unwrap();
            assert!(resume_resp.changed, "create_empty={create_empty}");
            assert!(
                backing.node_get(&owner_pause_id).unwrap().is_none_or(|n| n.deleted),
                "legacy pause should be cleaned up (create_empty={create_empty})"
            );
            assert_eq!(
                backing.node_get(POLICY_TASK_DISPATCH_PAUSE_ID).unwrap().unwrap().body["paused"],
                false
            );
            assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn s5a_external_hold_blocks_unpark_task_and_skips_in_unpark_all_and_reset_breaker() {
        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let cfg = FlywheelConfig::default();
        let ledger = BTreeMap::new();

        let hold = json!({
            "target": "upstream-goal-42",
            "reason": "Waiting on upstream milestone",
            "set_at_ms": 1_700_000_000_000i64
        });
        for (id, extra_hold, stage) in [
            ("t-held-canary", Some(hold.clone()), "canary"),
            ("t-held-dispatch", Some(hold), "dispatch"),
            ("t-free-dispatch", None, "dispatch"),
            ("t-free-canary", None, "canary"),
            // Invalid/blank external_hold must NOT count as active (matches ExternalHold contract).
            (
                "t-blank-hold",
                Some(json!({ "target": " ", "reason": "x" })),
                "dispatch",
            ),
        ] {
            let mut body = json!({
                "title": id,
                "status": "blocked",
                "parked": true,
                "circuit_open": true,
                "parked_stage": stage,
                "parked_reason": "parked",
            });
            if let Some(h) = extra_hold {
                body["external_hold"] = h;
            }
            store
                .commit_as(
                    &owner,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec![
                            "task".into(),
                            "status:blocked".into(),
                            "parked".into(),
                            "circuit-open".into(),
                        ],
                        owner: "human:owner".into(),
                        body,
                    }],
                )
                .unwrap();
        }

        let held_node = store.node_get("t-held-canary").unwrap().unwrap();
        assert!(has_active_external_hold(&held_node));
        assert!(!is_canary_parked_task(&held_node));
        let blank_node = store.node_get("t-blank-hold").unwrap().unwrap();
        assert!(!has_active_external_hold(&blank_node));

        // Single unpark_task fails closed with 409 held_external.
        let mut single = dispatch_req(ControlAction::UnparkTask);
        single.task_id = Some("t-held-dispatch".into());
        let err = handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &single, &ledger).unwrap_err();
        assert!(
            matches!(err, ControlError::Conflict { code: "held_external", .. }),
            "expected 409 held_external, got {err:?}"
        );
        assert_eq!(
            store.node_get("t-held-dispatch").unwrap().unwrap().body["status"],
            "blocked"
        );

        // unpark_all skips held tasks cleanly and unparks unheld ones.
        let mut all = dispatch_req(ControlAction::UnparkAll);
        all.task_ids = vec![
            "t-held-dispatch".into(),
            "t-free-dispatch".into(),
            "t-blank-hold".into(),
        ];
        let (all_resp, _) = handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &all, &ledger).unwrap();
        assert_eq!(all_resp.detail["unparked_count"], 2);
        assert_eq!(all_resp.detail["skipped_held_count"], 1);
        assert_eq!(all_resp.detail["skipped_held_ids"], json!(["t-held-dispatch"]));
        assert_eq!(all_resp.detail["failed_count"], 0);
        assert_eq!(
            store.node_get("t-held-dispatch").unwrap().unwrap().body["status"],
            "blocked"
        );
        assert_eq!(
            store.node_get("t-free-dispatch").unwrap().unwrap().body["status"],
            "todo"
        );

        // reset_breaker(unpark_canary_tasks=true) skips held canary task, unparks free canary task.
        let mut rb = dispatch_req(ControlAction::ResetBreaker);
        rb.unpark_canary_tasks = true;
        rb.confirmed = true;
        rb.reason = Some("canary restored".into());
        let (rb_resp, _) = handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &rb, &ledger).unwrap();
        assert_eq!(
            rb_resp.detail["unparked_canary_task_ids"],
            json!(["t-free-canary"])
        );
        let held_after = store.node_get("t-held-canary").unwrap().unwrap();
        assert_eq!(held_after.body["status"], "blocked");
        assert_eq!(held_after.body["external_hold"]["target"], "upstream-goal-42");
        assert_eq!(
            store.node_get("t-free-canary").unwrap().unwrap().body["status"],
            "todo"
        );
    }
}

