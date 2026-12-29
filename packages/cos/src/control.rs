//! Human-verified `cos/control` mutation surface returning [`ProofReceipt`] and
//! [`UndoHint`], including `PauseForHuman` draft approval/rejection/edit wired
//! to `inbox` and `agent_command` (`OneWayApproval`).

use crate::catalog::{
    append_status_tag_ops, current_status_values, decode_loop_def_node, read_cos_scope_policy,
    read_live_node, LoadedLoopDef,
};
use crate::event::validate_key;
use crate::loop_sm::{
    build_draft_command_params, evaluate_edge_step, truncate_text, CosDraft, CosLoopRun,
    DraftDecision, LoopOutcome, LoopRunStatus, RunRuntimeState, TransitionContext,
};
use crate::reactions::{append_reaction_row_ops, ReactionKind, ReactionWriteSpec};
use crate::tables::{
    cos_budget_ledger_spec, cos_reactions_spec, cos_timers_spec, map_commit_err, table_get,
    table_version_pre, try_read_ledger_row, try_read_timers_for_run, CosBudgetLedgerRow, CosTimer,
    CosTimerSpec, TimerStatus,
};
use crate::{
    CosError, CosErrorCode, CMD_COS_COMMITMENT_UPDATE, CMD_COS_CONTROL, CMD_COS_DRAFT_EXECUTE,
    COS_CONTROL_ENDPOINT, COS_NAMESPACE, DEFAULT_MAX_CONSECUTIVE_ERRORS,
    DEFAULT_MAX_REACTION_ROWS, EDGE_KIND_AWAITS, EDGE_KIND_INBOX_FOR, EDGE_KIND_RESOLVES,
    EVENT_DRAFT_RESOLVED, EVENT_LOOP_CONTROL, MAX_COCKPIT_QUERY_LIMIT, MAX_COS_SNOOZE_HORIZON_MS,
    MAX_DESCRIPTION_BYTES, MAX_TEXT_BYTES, NODE_KIND_COMMITMENT, NODE_KIND_INBOX,
    PAUSE_REASON_MANUAL, TABLE_COS_BUDGET_LEDGER, TABLE_COS_TIMERS,
};
use impromptu_core::state::{
    is_effective_multi_user_backend, is_human_principal, resolve_command_backend,
    resolve_store_members_caller_auth, sha256_hex_json, validate_client_op_id,
    verify_one_way_approval_backend, AgentCommandError, AgentCommandNode, AgentCommandResult,
    AgentCommandSpec, CommandContext, CommandHandler, CommandHandlerRegistry, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, Handle, Node, OneWayApproval, Precondition, StoreBackend,
    StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, E_APPROVAL_REQUIRED, E_HANDLER_FAILED,
    E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

const ATTENTION_TAG_PREFIX: &str = "attention:";
const POLICY_NODE_TAG: &str = "policy";
const TAG_DECISION_V1: &str = "decision:v1";
const TAG_ORIGIN_EXTERNAL_STORE: &str = "origin:external_store";
const EVENT_DECISION_RESOLVED: &str = "decision.resolved";
const EVENT_DECISION_CLOSED: &str = "decision.closed";
const EVENT_WAIT_RESOLVED: &str = "wait.resolved";
const EVENT_COMMITMENT_UPDATED: &str = "cos.commitment.updated";
const REVOKED_NODE_TAGS: [&str; 4] =
    ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

/// Optional host-supplied predicate identifying wait tags owned by `packages/swarm`
/// (e.g. `impromptu_swarm::is_waiting_tag`) so `cos` clears them
/// atomically in the same commit without taking a sibling crate dependency or duplicating the
/// tag-literal contract. When omitted, `cos` still deletes `awaits` edges, strips `attention:*`,
/// and emits `decision.resolved` / `decision.closed` + `wait.resolved` for `packages/swarm`'s
/// post-commit reconciler.
pub type WaitTagPredicate = fn(&str) -> bool;

fn default_untrusted_provenance() -> CommitProvenance {
    CommitProvenance::UntrustedData
}

/// Reversible action descriptor returned inside [`ProofReceipt::undo`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoHint {
    pub action: String,
    pub label: String,
    pub endpoint: String,
    pub payload: Value,
}

/// Compact mutation receipt returned by [`handle_cos_control`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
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

/// Closed set of human-verified `cos/control` actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CosControlAction {
    PauseRun,
    ResumeRun,
    CancelRun,
    ResetBreaker,
    KickRun,
    ApproveDraft,
    RejectDraft,
    EditDraft,
    PauseScope,
    ResumeScope,
}

impl CosControlAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PauseRun => "pause_run",
            Self::ResumeRun => "resume_run",
            Self::CancelRun => "cancel_run",
            Self::ResetBreaker => "reset_breaker",
            Self::KickRun => "kick_run",
            Self::ApproveDraft => "approve_draft",
            Self::RejectDraft => "reject_draft",
            Self::EditDraft => "edit_draft",
            Self::PauseScope => "pause_scope",
            Self::ResumeScope => "resume_scope",
        }
    }

    pub const fn door(self) -> DoorClass {
        match self {
            Self::ApproveDraft | Self::CancelRun => DoorClass::OneWay,
            Self::PauseRun
            | Self::ResumeRun
            | Self::ResetBreaker
            | Self::KickRun
            | Self::RejectDraft
            | Self::EditDraft
            | Self::PauseScope
            | Self::ResumeScope => DoorClass::TwoWay,
        }
    }
}

/// Typed request for `cos/control`. Omitted `provenance` defaults to
/// `UntrustedData` so callers must explicitly supply verified `Directive`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosControlReq {
    pub action: CosControlAction,
    pub caller_principal: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_payload_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
}

impl CosControlReq {
    /// Creates a `Directive`-provenance request for a verified human caller.
    pub fn human(action: CosControlAction, caller_principal: impl Into<String>) -> Self {
        Self {
            action,
            caller_principal: caller_principal.into(),
            provenance: CommitProvenance::Directive,
            run_id: None,
            draft_id: None,
            scope_id: None,
            expected_version: None,
            expected_payload_sha256: None,
            assignee_agent: None,
            reason: None,
            client_op_id: None,
        }
    }
}

/// Typed response returned by [`handle_cos_control`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosControlResp {
    pub ok: bool,
    pub action: String,
    pub changed: bool,
    pub receipt: ProofReceipt,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub detail: Value,
}

pub(crate) struct LoadedRun {
    pub node: Node,
    pub status: LoopRunStatus,
    pub run: CosLoopRun,
    pub ledger: CosBudgetLedgerRow,
    pub runtime: RunRuntimeState,
}

pub(crate) fn decode_run_status(node: &Node) -> Result<LoopRunStatus, CosError> {
    let vals = current_status_values(node);
    match vals.as_slice() {
        [s] => LoopRunStatus::parse(s).ok_or_else(|| {
            CosError::at(
                CosErrorCode::InvalidState,
                &node.id,
                format!("unknown cos.loop_run status '{s}'"),
            )
        }),
        _ => Err(CosError::at(
            CosErrorCode::InvalidState,
            &node.id,
            format!("cos.loop_run must have exactly one status:* tag (got {vals:?})"),
        )),
    }
}

pub(crate) fn provider_from_loop_def_id(loop_def_id: &str) -> Result<String, CosError> {
    let rest = loop_def_id
        .strip_prefix(crate::ID_PREFIX_LOOP_DEF)
        .ok_or_else(|| {
            CosError::at(
                CosErrorCode::InvalidField,
                "loop_def_id",
                format!("loop_def_id '{loop_def_id}' missing 'cos:loop_def:' prefix"),
            )
        })?;
    let (pkg, _) = rest.split_once(':').ok_or_else(|| {
        CosError::at(
            CosErrorCode::InvalidField,
            "loop_def_id",
            format!("loop_def_id '{loop_def_id}' missing '<pkg>:<id>'"),
        )
    })?;
    validate_key(pkg, "provider_pkg")?;
    Ok(pkg.to_string())
}

pub(crate) fn load_run(store: &dyn StoreBackend, run_id: &str) -> Result<LoadedRun, CosError> {
    let node = read_live_node(store, run_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            run_id,
            format!("cos.loop_run '{run_id}' not found"),
        )
    })?;
    let status = decode_run_status(&node)?;
    let run: CosLoopRun = serde_json::from_value(node.body.clone()).map_err(|err| {
        CosError::at(
            CosErrorCode::ParseError,
            run_id,
            format!("invalid cos.loop_run body: {err}"),
        )
    })?;
    let provider_pkg = provider_from_loop_def_id(&run.loop_def_id)?;
    let (ledger, runtime) = match try_read_ledger_row(store, run_id)? {
        Some(row) => {
            let rt = RunRuntimeState::from_value(&row.state_json, run_id)?;
            (row, rt)
        }
        None => {
            let rt = RunRuntimeState::default();
            let row = CosBudgetLedgerRow::fresh(
                run_id,
                &run.scope_id,
                &provider_pkg,
                run.started_at_ms,
                rt.to_value()?,
            );
            (row, rt)
        }
    };
    Ok(LoadedRun {
        node,
        status,
        run,
        ledger,
        runtime,
    })
}

pub(crate) fn load_loop_def(
    store: &dyn StoreBackend,
    loop_def_id: &str,
) -> Result<LoadedLoopDef, CosError> {
    let node = read_live_node(store, loop_def_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            loop_def_id,
            format!("cos.loop_def '{loop_def_id}' not found"),
        )
    })?;
    decode_loop_def_node(&node)
}

pub(crate) fn ensure_runtime_tables(store: &dyn StoreBackend) -> Result<(), CosError> {
    for spec in [
        cos_timers_spec(),
        cos_budget_ledger_spec(),
        cos_reactions_spec(),
    ] {
        store
            .ensure_table_spec(&spec)
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, &spec.name, msg))?;
    }
    Ok(())
}

pub(crate) fn append_timer_status_ops(
    store: &dyn StoreBackend,
    run_id: &str,
    target_status: TimerStatus,
    reason: &str,
    actor: &str,
    now_ms: i64,
    out: (&mut Vec<Precondition>, &mut Vec<CommitOp>),
) -> Result<usize, CosError> {
    let (pre, ops) = out;
    let timers = try_read_timers_for_run(store, run_id)?;
    let mut changed = 0usize;
    for mut timer in timers {
        let should_touch = match target_status {
            TimerStatus::Paused => timer.status == TimerStatus::Armed,
            TimerStatus::Cancelled => !timer.status.is_terminal(),
            TimerStatus::Armed | TimerStatus::Fired => false,
        };
        if !should_touch {
            continue;
        }
        pre.push(table_version_pre(
            TABLE_COS_TIMERS,
            &timer.timer_id,
            timer.version,
        ));
        timer.status = target_status;
        timer.pause_reason = Some(reason.to_string());
        timer.updated_at_ms = now_ms;
        ops.push(timer.to_put_op(actor)?);
        changed += 1;
    }
    Ok(changed)
}

pub(crate) fn append_resume_run_timers_ops(
    store: &dyn StoreBackend,
    run_id: &str,
    new_epoch: u64,
    actor: &str,
    now_ms: i64,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<usize, CosError> {
    let mut paused: Vec<CosTimer> = try_read_timers_for_run(store, run_id)?
        .into_iter()
        .filter(|t| t.status == TimerStatus::Paused)
        .collect();
    if paused.is_empty() {
        return Ok(0);
    }
    paused.sort_by(|a, b| {
        b.epoch
            .cmp(&a.epoch)
            .then(b.step_seq.cmp(&a.step_seq))
            .then(b.due_at_ms.cmp(&a.due_at_ms))
            .then(a.timer_id.cmp(&b.timer_id))
    });
    let mut kept_overdue = false;
    let mut resumed = 0usize;
    for mut timer in paused {
        pre.push(table_version_pre(
            TABLE_COS_TIMERS,
            &timer.timer_id,
            timer.version,
        ));
        if timer.due_at_ms <= now_ms {
            if !kept_overdue {
                kept_overdue = true;
                timer.status = TimerStatus::Armed;
                timer.epoch = new_epoch;
                timer.due_at_ms = now_ms;
                timer.pause_reason = None;
                resumed += 1;
            } else {
                timer.status = TimerStatus::Cancelled;
                timer.pause_reason = Some("catchup_coalesced".to_string());
            }
        } else {
            timer.status = TimerStatus::Armed;
            timer.epoch = new_epoch;
            timer.pause_reason = None;
            resumed += 1;
        }
        timer.updated_at_ms = now_ms;
        ops.push(timer.to_put_op(actor)?);
    }
    Ok(resumed)
}

pub(crate) fn append_arm_timer_op(
    store: &dyn StoreBackend,
    spec: &CosTimerSpec,
    actor: &str,
    now_ms: i64,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), CosError> {
    let existing = table_get(store, TABLE_COS_TIMERS, &spec.timer_id)?;
    let expected = existing.as_ref().and_then(|r| r.version).unwrap_or(0);
    pre.push(table_version_pre(
        TABLE_COS_TIMERS,
        &spec.timer_id,
        expected,
    ));
    let timer = CosTimer::from_spec(spec, now_ms)?;
    ops.push(timer.to_put_op(actor)?);
    Ok(())
}

fn require_human_directive_parts(
    caller_principal: &str,
    provenance: CommitProvenance,
) -> Result<String, CosError> {
    if provenance != CommitProvenance::Directive {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "provenance",
            format!(
                "cos/control requires verified human 'directive' provenance (got '{}')",
                provenance.as_str()
            ),
        ));
    }
    let caller = caller_principal.trim();
    if caller != caller_principal || !is_human_principal(caller) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "caller_principal",
            format!(
                "cos/control caller '{}' must be a canonical human:* principal",
                caller_principal
            ),
        ));
    }
    Ok(caller.to_string())
}

fn require_human_directive(req: &CosControlReq) -> Result<String, CosError> {
    require_human_directive_parts(&req.caller_principal, req.provenance)
}

fn directive_meta_for(client_op_id: Option<&str>) -> Result<CommitMeta, CosError> {
    let client_op_id = match client_op_id {
        Some(raw) => {
            let clean = validate_client_op_id(raw)
                .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "client_op_id", msg))?;
            Some(clean.to_string())
        }
        None => None,
    };
    Ok(CommitMeta {
        provenance: Some(CommitProvenance::Directive),
        client_op_id,
        ..CommitMeta::default()
    })
}

fn directive_meta(req: &CosControlReq) -> Result<CommitMeta, CosError> {
    directive_meta_for(req.client_op_id.as_deref())
}

fn require_field<'a>(val: Option<&'a str>, field: &str) -> Result<&'a str, CosError> {
    let Some(s) = val else {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            format!("cos/control requires '{field}'"),
        ));
    };
    validate_key(s, field)?;
    Ok(s)
}

fn check_expected_version(node: &Node, expected: Option<u64>) -> Result<(), CosError> {
    if let Some(exp) = expected {
        if node.version != exp {
            return Err(CosError::at(
                CosErrorCode::CasConflict,
                &node.id,
                format!("expected version {exp}, found {}", node.version),
            ));
        }
    }
    Ok(())
}

fn make_receipt(
    req: &CosControlReq,
    actor: &str,
    store_seq: u64,
    touched_ids: Vec<String>,
    undo: Option<UndoHint>,
) -> ProofReceipt {
    let op_id = req
        .client_op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("cos-ctrl-{store_seq}"));
    ProofReceipt {
        op_id,
        store_seq,
        door: req.action.door(),
        actor: actor.to_string(),
        touched_ids,
        undo,
    }
}

fn run_undo(action: CosControlAction, label: &str, run_id: &str) -> UndoHint {
    UndoHint {
        action: action.as_str().to_string(),
        label: label.to_string(),
        endpoint: COS_CONTROL_ENDPOINT.to_string(),
        payload: json!({
            "action": action.as_str(),
            "run_id": run_id,
        }),
    }
}

fn control_event(actor: &str, target: &str, action: CosControlAction, detail: Value) -> CommitOp {
    CommitOp::EmitEvent {
        kind: EVENT_LOOP_CONTROL.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload: json!({
            "action": action.as_str(),
            "actor": actor,
            "detail": detail,
        }),
    }
}

fn handle_scope_toggle(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    caller: &str,
    paused: bool,
) -> Result<CosControlResp, CosError> {
    let scope_id = require_field(req.scope_id.as_deref(), "scope_id")?;
    let snap = read_cos_scope_policy(store, scope_id)?;
    if let Some(exp) = req.expected_version {
        if snap.version != exp {
            return Err(CosError::at(
                CosErrorCode::CasConflict,
                &snap.node_id,
                format!("expected version {exp}, found {}", snap.version),
            ));
        }
    }
    let mut next_policy = snap.policy.clone();
    let changed = next_policy.paused != paused;
    next_policy.paused = paused;
    next_policy.pause_reason = if paused {
        req.reason
            .as_deref()
            .map(|r| truncate_text(r.trim(), MAX_TEXT_BYTES))
            .filter(|r| !r.is_empty())
    } else {
        None
    };
    next_policy.validate(scope_id, &snap.node_id)?;
    let body = serde_json::to_value(&next_policy).map_err(|err| {
        CosError::at(CosErrorCode::ParseError, &snap.node_id, err.to_string())
    })?;
    let detail = json!({ "scope_id": scope_id, "paused": paused });
    let write_op = if snap.version == 0 {
        CommitOp::PutNode {
            id: Some(snap.node_id.clone()),
            tags: vec![POLICY_NODE_TAG.to_string()],
            owner: caller.to_string(),
            body,
        }
    } else {
        CommitOp::PatchNode {
            id: snap.node_id.clone(),
            patch: json!({
                "paused": paused,
                "pause_reason": next_policy.pause_reason,
            }),
            actor: caller.to_string(),
        }
    };
    let ops = vec![
        write_op,
        control_event(caller, &format!("node:{}", snap.node_id), req.action, detail.clone()),
    ];
    let meta = directive_meta(req)?;
    let res = store
        .commit_with_meta(caller, &[snap.precondition()], &ops, &meta)
        .map_err(|err| map_commit_err(&snap.node_id, err))?;
    let (undo_action, undo_label) = if paused {
        (CosControlAction::ResumeScope, "Resume CoS in scope")
    } else {
        (CosControlAction::PauseScope, "Pause CoS in scope")
    };
    let undo = Some(UndoHint {
        action: undo_action.as_str().to_string(),
        label: undo_label.to_string(),
        endpoint: COS_CONTROL_ENDPOINT.to_string(),
        payload: json!({ "action": undo_action.as_str(), "scope_id": scope_id }),
    });
    Ok(CosControlResp {
        ok: true,
        action: req.action.as_str().to_string(),
        changed,
        receipt: make_receipt(req, caller, res.head_seq, vec![snap.node_id], undo),
        detail,
    })
}

fn handle_run_action(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    caller: &str,
    now_ms: i64,
    is_wait_tag: Option<WaitTagPredicate>,
) -> Result<CosControlResp, CosError> {
    let run_id = require_field(req.run_id.as_deref(), "run_id")?;
    ensure_runtime_tables(store)?;
    let mut loaded = load_run(store, run_id)?;
    check_expected_version(&loaded.node, req.expected_version)?;
    let mut pre = vec![
        Precondition::NodeVersion {
            id: run_id.to_string(),
            expected: loaded.node.version,
        },
        table_version_pre(TABLE_COS_BUDGET_LEDGER, run_id, loaded.ledger.version),
    ];
    let mut ops = Vec::new();
    let mut touched_ids = vec![run_id.to_string()];
    let (next_status, undo) = match req.action {
        CosControlAction::PauseRun => {
            if loaded.status.is_terminal() {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    run_id,
                    "cannot pause a completed run",
                ));
            }
            if loaded.status == LoopRunStatus::Paused {
                return Ok(CosControlResp {
                    ok: true,
                    action: req.action.as_str().to_string(),
                    changed: false,
                    receipt: make_receipt(
                        req,
                        caller,
                        0,
                        vec![run_id.to_string()],
                        Some(run_undo(CosControlAction::ResumeRun, "Resume loop run", run_id)),
                    ),
                    detail: json!({ "run_id": run_id, "status": "paused" }),
                });
            }
            let reason = req
                .reason
                .as_deref()
                .map(|r| truncate_text(r.trim(), MAX_TEXT_BYTES))
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| PAUSE_REASON_MANUAL.to_string());
            loaded.runtime.pre_pause_status = Some(match loaded.status {
                LoopRunStatus::Running => LoopRunStatus::Ready,
                other => other,
            });
            loaded.run.epoch = loaded.run.epoch.saturating_add(1);
            loaded.run.pause_reason = Some(reason.clone());
            loaded.run.updated_at_ms = now_ms;
            let _ = append_timer_status_ops(
                store,
                run_id,
                TimerStatus::Paused,
                &reason,
                caller,
                now_ms,
                (&mut pre, &mut ops),
            )?;
            (
                LoopRunStatus::Paused,
                Some(run_undo(CosControlAction::ResumeRun, "Resume loop run", run_id)),
            )
        }
        CosControlAction::ResumeRun => {
            if loaded.status != LoopRunStatus::Paused {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    run_id,
                    format!("cannot resume run in status '{}'", loaded.status.as_str()),
                ));
            }
            let policy = read_cos_scope_policy(store, &loaded.run.scope_id)?;
            if policy.policy.paused {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    &policy.node_id,
                    format!("scope '{}' is paused", loaded.run.scope_id),
                ));
            }
            let loop_def = load_loop_def(store, &loaded.run.loop_def_id)?;
            let _ = crate::pump::verify_binding_active(
                store,
                &loaded.run.binding_id,
                &loaded.run.scope_id,
                &loop_def,
            )?;
            pre.push(policy.precondition());
            let target = loaded
                .runtime
                .pre_pause_status
                .take()
                .unwrap_or(LoopRunStatus::Ready);
            loaded.run.pause_reason = None;
            loaded.run.updated_at_ms = now_ms;
            loaded.ledger.last_activity_ms = now_ms;
            let _ = append_resume_run_timers_ops(
                store,
                run_id,
                loaded.run.epoch,
                caller,
                now_ms,
                &mut pre,
                &mut ops,
            )?;
            (
                target,
                Some(run_undo(CosControlAction::PauseRun, "Pause loop run", run_id)),
            )
        }
        CosControlAction::CancelRun => {
            if loaded.status.is_terminal() {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    run_id,
                    "run is already done",
                ));
            }
            loaded.run.epoch = loaded.run.epoch.saturating_add(1);
            loaded.run.step_seq = loaded.run.step_seq.saturating_add(1);
            loaded.run.outcome = Some(LoopOutcome::Cancelled);
            loaded.run.summary = req
                .reason
                .as_deref()
                .map(|r| truncate_text(r.trim(), MAX_DESCRIPTION_BYTES))
                .filter(|r| !r.is_empty());
            let prev_draft_id = loaded.run.pending_draft_id.take();
            let prev_human = loaded.runtime.pending_human.take();
            loaded.run.next_due_at_ms = None;
            loaded.run.pause_reason = None;
            loaded.run.updated_at_ms = now_ms;
            loaded.runtime.pending_wait = None;
            loaded.runtime.pre_pause_status = None;
            let cancel_reason = loaded
                .run
                .summary
                .as_deref()
                .unwrap_or("loop run cancelled")
                .to_string();
            if let Some(ref draft_id) = prev_draft_id {
                if let Some(draft_node) = read_live_node(store, draft_id)? {
                    let draft: CosDraft = serde_json::from_value(draft_node.body.clone())
                        .map_err(|err| {
                            CosError::at(
                                CosErrorCode::ParseError,
                                draft_id,
                                format!("invalid cos.draft body: {err}"),
                            )
                        })?;
                    if draft.approval_decision.is_none() {
                        pre.push(Precondition::NodeVersion {
                            id: draft_node.id.clone(),
                            expected: draft_node.version,
                        });
                        // Preserve `draft.schema.json` enum without fabricating human rejection.
                        ops.push(CommitOp::PatchNode {
                            id: draft_node.id.clone(),
                            patch: json!({
                                "approval_decision": DraftDecision::Expired.as_str(),
                                "approved_by": Value::Null,
                                "approved_digest": Value::Null,
                            }),
                            actor: caller.to_string(),
                        });
                        append_status_tag_ops(&draft_node, "cancelled", caller, &mut ops);
                        remove_attention_tags(&draft_node, caller, &mut ops);
                        ops.push(CommitOp::EmitEvent {
                            kind: EVENT_DRAFT_RESOLVED.to_string(),
                            actor: caller.to_string(),
                            target: format!("node:{}", draft_node.id),
                            payload: json!({
                                "draft_id": draft_node.id,
                                "inbox_id": prev_human.as_ref().map(|h| h.inbox_id.as_str()),
                                "run_id": run_id,
                                "scope_id": loaded.run.scope_id,
                                "decision": DraftDecision::Expired.as_str(),
                                "reason": "run_cancelled",
                                "close_reason": cancel_reason,
                            }),
                        });
                        touched_ids.push(draft_node.id);
                    }
                }
            }
            if let Some(ref pending) = prev_human {
                if let Some(inbox_node) = read_live_node(store, &pending.inbox_id)? {
                    if append_cancel_pending_inbox_ops(
                        store,
                        &inbox_node,
                        caller,
                        &cancel_reason,
                        now_ms,
                        is_wait_tag,
                        (&mut pre, &mut ops),
                    )? {
                        touched_ids.push(inbox_node.id);
                    }
                }
            }
            let _ = append_timer_status_ops(
                store,
                run_id,
                TimerStatus::Cancelled,
                "cancelled",
                caller,
                now_ms,
                (&mut pre, &mut ops),
            )?;
            (LoopRunStatus::Done, None)
        }
        CosControlAction::ResetBreaker => {
            if loaded.status != LoopRunStatus::CircuitOpen {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    run_id,
                    format!(
                        "reset_breaker requires status 'circuit_open' (got '{}')",
                        loaded.status.as_str()
                    ),
                ));
            }
            let policy = read_cos_scope_policy(store, &loaded.run.scope_id)?;
            if policy.policy.paused {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    &policy.node_id,
                    format!("scope '{}' is paused", loaded.run.scope_id),
                ));
            }
            pre.push(policy.precondition());
            loaded.run.epoch = loaded.run.epoch.saturating_add(1);
            loaded.run.consecutive_errors = 0;
            loaded.run.last_error = None;
            loaded.run.pause_reason = None;
            loaded.run.next_due_at_ms = None;
            loaded.run.updated_at_ms = now_ms;
            loaded.ledger.burst_iterations = 0;
            loaded.ledger.last_activity_ms = now_ms;
            (
                LoopRunStatus::Ready,
                Some(run_undo(CosControlAction::PauseRun, "Pause loop run", run_id)),
            )
        }
        CosControlAction::KickRun => {
            if loaded.status != LoopRunStatus::Sleeping {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    run_id,
                    format!(
                        "kick_run requires status 'sleeping' (got '{}')",
                        loaded.status.as_str()
                    ),
                ));
            }
            let policy = read_cos_scope_policy(store, &loaded.run.scope_id)?;
            if policy.policy.paused {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    &policy.node_id,
                    format!("scope '{}' is paused", loaded.run.scope_id),
                ));
            }
            pre.push(policy.precondition());
            loaded.run.next_due_at_ms = None;
            loaded.run.updated_at_ms = now_ms;
            loaded.ledger.last_activity_ms = now_ms;
            let _ = append_timer_status_ops(
                store,
                run_id,
                TimerStatus::Cancelled,
                "manual_kick",
                caller,
                now_ms,
                (&mut pre, &mut ops),
            )?;
            (
                LoopRunStatus::Ready,
                Some(run_undo(CosControlAction::PauseRun, "Pause loop run", run_id)),
            )
        }
        _ => {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "action",
                "unsupported run control action",
            ));
        }
    };

    loaded.ledger.state_json = loaded.runtime.to_value()?;
    loaded.ledger.updated_at_ms = now_ms;
    ops.push(CommitOp::PatchNode {
        id: run_id.to_string(),
        patch: loaded.run.to_mutable_patch()?,
        actor: caller.to_string(),
    });
    append_status_tag_ops(&loaded.node, next_status.as_str(), caller, &mut ops);
    ops.push(loaded.ledger.to_put_op(caller)?);
    let detail = json!({
        "run_id": run_id,
        "scope_id": loaded.run.scope_id,
        "status": next_status.as_str(),
        "epoch": loaded.run.epoch,
    });
    ops.push(control_event(
        caller,
        &format!("node:{run_id}"),
        req.action,
        detail.clone(),
    ));

    let meta = directive_meta(req)?;
    let res = store
        .commit_with_meta(caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(run_id, err))?;
    Ok(CosControlResp {
        ok: true,
        action: req.action.as_str().to_string(),
        changed: true,
        receipt: make_receipt(req, caller, res.head_seq, touched_ids, undo),
        detail,
    })
}

fn remove_attention_tags(node: &Node, actor: &str, ops: &mut Vec<CommitOp>) {
    let attention: Vec<String> = node
        .tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| t.starts_with(ATTENTION_TAG_PREFIX))
        .collect();
    if !attention.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: attention,
            actor: actor.to_string(),
        });
    }
}

fn has_tag_ci(node: &Node, want: &str) -> bool {
    node.tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(want))
}

fn is_pending_inbox_node(node: &Node) -> bool {
    if node.deleted || !has_tag_ci(node, NODE_KIND_INBOX) {
        return false;
    }
    if node.tags.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        low.starts_with("status:") && low != "status:pending"
    }) {
        return false;
    }
    node.body
        .get("status")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().eq_ignore_ascii_case("pending"))
}

fn append_clear_waits_ops(
    store: &dyn StoreBackend,
    node: &Node,
    actor: &str,
    reason: &str,
    is_wait_tag: Option<WaitTagPredicate>,
    always_emit: bool,
    ops: &mut Vec<CommitOp>,
) -> Result<(), CosError> {
    let mut remove_tags = Vec::new();
    let mut cleared_wait_tags = BTreeSet::new();
    for raw in &node.tags {
        let low = raw.trim().to_ascii_lowercase();
        if low.starts_with(ATTENTION_TAG_PREFIX) {
            remove_tags.push(low);
        } else if is_wait_tag.is_some_and(|pred| pred(&low)) {
            cleared_wait_tags.insert(low.clone());
            remove_tags.push(low);
        }
    }
    if !remove_tags.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: remove_tags,
            actor: actor.to_string(),
        });
    }
    let awaits = store
        .edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_AWAITS))
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, &node.id, msg))?;
    let mut cleared_targets = BTreeSet::new();
    for edge in &awaits {
        if let Ok(dst) = Handle::parse(&edge.dst) {
            cleared_targets.insert(edge.dst.trim().to_ascii_lowercase());
            ops.push(CommitOp::DeleteEdge {
                src: node.id.clone(),
                dst,
                kind: Some(EDGE_KIND_AWAITS.to_string()),
                actor: actor.to_string(),
            });
        }
    }
    if always_emit || !cleared_targets.is_empty() || !cleared_wait_tags.is_empty() {
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_WAIT_RESOLVED.to_string(),
            actor: actor.to_string(),
            target: node.id.clone(),
            payload: json!({
                "node_id": node.id,
                "resolved_by": actor,
                "reason": reason,
                "cleared_targets": cleared_targets,
                "cleared_tags": cleared_wait_tags,
            }),
        });
    }
    Ok(())
}

fn append_cancel_pending_inbox_ops(
    store: &dyn StoreBackend,
    inbox_node: &Node,
    caller: &str,
    reason: &str,
    now_ms: i64,
    is_wait_tag: Option<WaitTagPredicate>,
    (pre, ops): (&mut Vec<Precondition>, &mut Vec<CommitOp>),
) -> Result<bool, CosError> {
    if !is_pending_inbox_node(inbox_node) {
        return Ok(false);
    }
    pre.push(Precondition::NodeVersion {
        id: inbox_node.id.clone(),
        expected: inbox_node.version,
    });
    let mut patch = json!({
        "status": "cancelled",
        "close_reason": reason,
        "closed_at_ms": now_ms,
        "closed_by": caller,
    });
    let prev_dec_status = inbox_node
        .body
        .get("decision_status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if has_tag_ci(inbox_node, TAG_DECISION_V1) || prev_dec_status.is_some() {
        patch["decision_status"] = json!("cancelled");
    }
    ops.push(CommitOp::PatchNode {
        id: inbox_node.id.clone(),
        patch,
        actor: caller.to_string(),
    });
    append_status_tag_ops(inbox_node, "cancelled", caller, ops);
    append_clear_waits_ops(store, inbox_node, caller, "closed", is_wait_tag, true, ops)?;
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_CLOSED.to_string(),
        actor: caller.to_string(),
        target: inbox_node.id.clone(),
        payload: json!({
            "node_id": inbox_node.id,
            "request_id": inbox_node.id,
            "status": "cancelled",
            "prev_decision_status": prev_dec_status.as_deref().unwrap_or("open"),
            "decision_status": "cancelled",
            "close_reason": reason,
            "actor": caller,
            "closed_by": caller,
            "at_ms": now_ms,
            "handles": [format!("node:{}", inbox_node.id)],
        }),
    });
    Ok(true)
}

fn handle_draft_action(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    caller: &str,
    now_ms: i64,
    is_wait_tag: Option<WaitTagPredicate>,
) -> Result<CosControlResp, CosError> {
    let draft_id = require_field(req.draft_id.as_deref(), "draft_id")?;
    ensure_runtime_tables(store)?;
    let draft_node = read_live_node(store, draft_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            draft_id,
            format!("cos.draft '{draft_id}' not found"),
        )
    })?;
    check_expected_version(&draft_node, req.expected_version)?;
    let draft: CosDraft = serde_json::from_value(draft_node.body.clone()).map_err(|err| {
        CosError::at(
            CosErrorCode::ParseError,
            draft_id,
            format!("invalid cos.draft body: {err}"),
        )
    })?;
    if draft.execution_door != DoorClass::OneWay {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            draft_id,
            "cos.draft execution_door must be 'one_way'",
        ));
    }
    if !draft.approver_principal.eq_ignore_ascii_case(caller) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            draft_id,
            format!(
                "caller '{caller}' is not designated approver_principal '{}'",
                draft.approver_principal
            ),
        ));
    }
    if draft.approval_decision.is_some() {
        return Err(CosError::at(
            CosErrorCode::InvalidState,
            draft_id,
            "cos.draft has already been decided",
        ));
    }
    if let Some(ref req_run) = req.run_id {
        if req_run != &draft.loop_run_id {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "run_id",
                format!(
                    "run_id '{req_run}' does not match draft loop_run_id '{}'",
                    draft.loop_run_id
                ),
            ));
        }
    }

    let run_id = draft.loop_run_id.clone();
    let loaded = load_run(store, &run_id)?;
    if loaded.status != LoopRunStatus::PausedHuman
        || loaded.run.pending_draft_id.as_deref() != Some(draft_id)
    {
        return Err(CosError::at(
            CosErrorCode::InvalidState,
            &run_id,
            format!("run '{run_id}' is not paused_human on draft '{draft_id}'"),
        ));
    }
    let pending = loaded
        .runtime
        .pending_human
        .clone()
        .filter(|p| p.draft_id == draft_id)
        .ok_or_else(|| {
            CosError::at(
                CosErrorCode::InvalidState,
                &run_id,
                format!("missing pending_human metadata for draft '{draft_id}'"),
            )
        })?;
    let inbox_node = read_live_node(store, &pending.inbox_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            &pending.inbox_id,
            format!("linked inbox node '{}' not found", pending.inbox_id),
        )
    })?;
    let policy = read_cos_scope_policy(store, &loaded.run.scope_id)?;
    if policy.policy.paused {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            &policy.node_id,
            format!("scope '{}' is paused", loaded.run.scope_id),
        ));
    }
    let loop_def = load_loop_def(store, &loaded.run.loop_def_id)?;

    let actual_payload_sha = draft.compute_payload_sha256();
    let cmd_params = build_draft_command_params(draft_id, &draft);
    let actual_params_sha = sha256_hex_json(&cmd_params);

    let (decision_kind, target_step, allow_actuate, inbox_status, verdict) = match req.action {
        CosControlAction::ApproveDraft => {
            if let Some(exp_ms) = draft.expires_at_ms {
                if exp_ms <= now_ms {
                    return Err(CosError::at(
                        CosErrorCode::ApprovalRequired,
                        draft_id,
                        format!("cos.draft '{draft_id}' expired ({exp_ms} <= {now_ms})"),
                    ));
                }
            }
            if actual_payload_sha != draft.payload_sha256
                || actual_payload_sha != pending.payload_sha256
                || actual_params_sha != pending.params_sha256
            {
                return Err(CosError::at(
                    CosErrorCode::ApprovalRequired,
                    draft_id,
                    "cos.draft payload digest mismatch (draft tampered before approval)",
                ));
            }
            let expected_sha = req.expected_payload_sha256.as_deref().ok_or_else(|| {
                CosError::at(
                    CosErrorCode::ApprovalRequired,
                    "expected_payload_sha256",
                    "approve_draft requires expected_payload_sha256 bound to the reviewed payload",
                )
            })?;
            if !expected_sha.eq_ignore_ascii_case(&actual_payload_sha) {
                return Err(CosError::at(
                    CosErrorCode::ApprovalRequired,
                    "expected_payload_sha256",
                    "expected_payload_sha256 does not match staged draft payload_sha256",
                ));
            }
            (
                DraftDecision::Approved,
                pending.on_approve.clone(),
                true,
                "resolved",
                "approved",
            )
        }
        CosControlAction::RejectDraft => (
            DraftDecision::Rejected,
            pending.on_reject.clone(),
            false,
            "denied",
            "rejected",
        ),
        CosControlAction::EditDraft => {
            let edit_step = pending.on_edit.clone().ok_or_else(|| {
                CosError::at(
                    CosErrorCode::InvalidState,
                    draft_id,
                    "staged draft does not declare an on_edit step",
                )
            })?;
            (
                DraftDecision::Edited,
                edit_step,
                false,
                "denied",
                "rejected",
            )
        }
        _ => {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "action",
                "unsupported draft control action",
            ));
        }
    };

    let tctx = TransitionContext {
        run_id: &run_id,
        provider_pkg: &loop_def.provider_pkg,
        loop_def: &loop_def.def,
        graph: &loop_def.graph,
        policy: &policy.policy,
        run: &loaded.run,
        ledger: &loaded.ledger,
        runtime: &loaded.runtime,
        child_split: None,
        now_ms,
        max_consecutive_errors: DEFAULT_MAX_CONSECUTIVE_ERRORS,
    };
    let mut step_dec = evaluate_edge_step(
        &tctx,
        &loaded.run.current_step,
        &target_step,
        0,
        true,
        allow_actuate,
        false,
    )
    .map_err(|rej| CosError::at(CosErrorCode::PolicyViolation, &run_id, rej.reason))?;

    if decision_kind == DraftDecision::Approved {
        step_dec.next_run.pending_draft_id = Some(draft_id.to_string());
        step_dec.next_runtime.pending_human = Some(pending.clone());
    } else {
        step_dec.next_run.pending_draft_id = None;
        step_dec.next_runtime.pending_human = None;
        if let Some(ref note) = req.reason {
            if !note.trim().is_empty() {
                step_dec.next_run.summary = Some(truncate_text(note.trim(), MAX_DESCRIPTION_BYTES));
            }
        }
    }
    step_dec.next_ledger.state_json = step_dec.next_runtime.to_value()?;
    step_dec.next_ledger.updated_at_ms = now_ms;

    let mut pre = vec![
        Precondition::NodeVersion {
            id: draft_id.to_string(),
            expected: draft_node.version,
        },
        Precondition::NodeVersion {
            id: inbox_node.id.clone(),
            expected: inbox_node.version,
        },
        Precondition::NodeVersion {
            id: run_id.clone(),
            expected: loaded.node.version,
        },
        policy.precondition(),
        table_version_pre(TABLE_COS_BUDGET_LEDGER, &run_id, loaded.ledger.version),
    ];
    let mut ops = Vec::new();
    let mut touched_ids = vec![draft_id.to_string(), inbox_node.id.clone()];

    let approved_digest = (decision_kind == DraftDecision::Approved).then_some(&actual_payload_sha);
    ops.push(CommitOp::PatchNode {
        id: draft_id.to_string(),
        patch: json!({
            "approval_decision": decision_kind.as_str(),
            "approved_by": caller,
            "approved_digest": approved_digest,
        }),
        actor: caller.to_string(),
    });
    ops.push(CommitOp::PatchNode {
        id: inbox_node.id.clone(),
        patch: json!({
            "status": inbox_status,
            "verdict": verdict,
            "decision": verdict,
            "resolved_by": caller,
            "resolved_at_ms": now_ms,
            "approved_digest": approved_digest,
        }),
        actor: caller.to_string(),
    });
    append_status_tag_ops(&inbox_node, inbox_status, caller, &mut ops);
    append_clear_waits_ops(
        store,
        &inbox_node,
        caller,
        "decided",
        is_wait_tag,
        true,
        &mut ops,
    )?;
    let resolves_dst = Handle::Node(draft_id.to_string());
    let has_resolves = !store
        .edge_list_kind(
            Some(&inbox_node.id),
            Some(&resolves_dst.as_str()),
            Some(EDGE_KIND_RESOLVES),
        )
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, &inbox_node.id, msg))?
        .is_empty();
    if !has_resolves {
        ops.push(CommitOp::PutEdge {
            actor: caller.to_string(),
            src: inbox_node.id.clone(),
            dst: resolves_dst,
            kind: Some(EDGE_KIND_RESOLVES.to_string()),
        });
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_RESOLVED.to_string(),
        actor: caller.to_string(),
        target: inbox_node.id.clone(),
        payload: json!({
            "node_id": inbox_node.id,
            "request_id": inbox_node.id,
            "status": inbox_status,
            "verdict": verdict,
            "decision": decision_kind.as_str(),
            "draft_id": draft_id,
            "run_id": run_id,
            "resolved_by": caller,
            "actor": caller,
            "at_ms": now_ms,
            "handles": [format!("node:{}", inbox_node.id)],
        }),
    });

    if decision_kind == DraftDecision::Approved {
        let assignee_raw = req.assignee_agent.as_deref().unwrap_or(COS_NAMESPACE);
        let assignee = assignee_raw.strip_prefix("agent:").unwrap_or(assignee_raw);
        validate_key(assignee, "assignee_agent")?;
        let mut spec = AgentCommandSpec::new(
            pending.command_id.clone(),
            Handle::Agent(assignee.to_string()),
            CMD_COS_DRAFT_EXECUTE,
            DoorClass::OneWay,
        );
        spec.params = cmd_params;
        spec.client_op_id = draft.client_op_id.clone();
        spec.expires_at_ms = draft.expires_at_ms;
        spec.approval = Some(OneWayApproval {
            approval_ref: inbox_node.id.clone(),
            approved_by: caller.to_string(),
            approved_at_ms: Some(now_ms),
        });
        pre.push(Precondition::NodeVersion {
            id: pending.command_id.clone(),
            expected: 0,
        });
        let cmd_ops = spec
            .to_commit_ops(caller)
            .map_err(|msg| CosError::at(CosErrorCode::InvalidField, &pending.command_id, msg))?;
        ops.extend(cmd_ops);
        touched_ids.push(pending.command_id.clone());
    } else if let Some(reaction_kind) = match decision_kind {
        DraftDecision::Rejected => Some(ReactionKind::Reject),
        DraftDecision::Edited => Some(ReactionKind::Edit),
        _ => None,
    } {
        // Record the human draft rejection/edit silently in cos_reactions so
        // callers can stage a kb:proposed preference proposal (never
        // auto-promoting into L0 memory).
        let category = format!("draft:{}", draft.target_tool);
        let revision = i64::try_from(draft_node.version).unwrap_or(i64::MAX);
        let _ = append_reaction_row_ops(
            store,
            &ReactionWriteSpec {
                scope_id: &draft.scope_id,
                category: &category,
                fingerprint: draft_id,
                kind: reaction_kind,
                severity: 0,
                revision,
                actor: caller,
                now_ms,
            },
            DEFAULT_MAX_REACTION_ROWS,
            (&mut pre, &mut ops),
        )?;
    }

    if let Some(ref timer_spec) = step_dec.arm_timer {
        append_arm_timer_op(store, timer_spec, caller, now_ms, &mut pre, &mut ops)?;
    }

    ops.push(CommitOp::PatchNode {
        id: run_id.clone(),
        patch: step_dec.next_run.to_mutable_patch()?,
        actor: caller.to_string(),
    });
    append_status_tag_ops(&loaded.node, step_dec.next_status.as_str(), caller, &mut ops);
    ops.push(step_dec.next_ledger.to_put_op(caller)?);
    touched_ids.push(run_id.clone());

    let detail = json!({
        "draft_id": draft_id,
        "inbox_id": inbox_node.id,
        "command_id": pending.command_id,
        "run_id": run_id,
        "scope_id": loaded.run.scope_id,
        "decision": decision_kind.as_str(),
        "approved_digest": approved_digest,
        "next_status": step_dec.next_status.as_str(),
        "next_step": step_dec.next_run.current_step,
    });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DRAFT_RESOLVED.to_string(),
        actor: caller.to_string(),
        target: format!("node:{draft_id}"),
        payload: detail.clone(),
    });
    ops.push(control_event(
        caller,
        &format!("node:{run_id}"),
        req.action,
        detail.clone(),
    ));

    let meta = directive_meta(req)?;
    let res = store
        .commit_with_meta(caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(draft_id, err))?;
    let undo_label = if decision_kind == DraftDecision::Approved {
        "Pause run before draft actuation"
    } else {
        "Pause loop run"
    };
    let undo = Some(run_undo(CosControlAction::PauseRun, undo_label, &run_id));
    Ok(CosControlResp {
        ok: true,
        action: req.action.as_str().to_string(),
        changed: true,
        receipt: make_receipt(req, caller, res.head_seq, touched_ids, undo),
        detail,
    })
}

/// Executes one human-verified `cos/control` mutation against `store`,
/// returning a [`ProofReceipt`] (and [`UndoHint`] where reversible).
pub fn handle_cos_control(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    now_ms: i64,
) -> Result<CosControlResp, CosError> {
    handle_cos_control_with_wait_tag_filter(store, req, now_ms, None)
}

/// Same as [`handle_cos_control`], additionally stripping tags matched by `is_wait_tag`
/// atomically in the same commit as draft resolution or `CancelRun` inbox cancellation.
pub fn handle_cos_control_with_wait_tag_filter(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    now_ms: i64,
    is_wait_tag: Option<WaitTagPredicate>,
) -> Result<CosControlResp, CosError> {
    let caller = require_human_directive(req)?;
    match req.action {
        CosControlAction::PauseScope => handle_scope_toggle(store, req, &caller, true),
        CosControlAction::ResumeScope => handle_scope_toggle(store, req, &caller, false),
        CosControlAction::PauseRun
        | CosControlAction::ResumeRun
        | CosControlAction::CancelRun
        | CosControlAction::ResetBreaker
        | CosControlAction::KickRun => handle_run_action(store, req, &caller, now_ms, is_wait_tag),
        CosControlAction::ApproveDraft
        | CosControlAction::RejectDraft
        | CosControlAction::EditDraft => {
            handle_draft_action(store, req, &caller, now_ms, is_wait_tag)
        }
    }
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Typed request for `cos.commitment.update` ([`handle_cos_commitment_update`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosCommitmentUpdateReq {
    pub commitment_id: String,
    pub caller_principal: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    /// `Some(Some(ts))` sets `snoozed_until_ms` (positive, `<= now_ms + 365d`);
    /// `Some(None)` clears it (`null`); `None` leaves it unchanged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub snoozed_until_ms: Option<Option<i64>>,
    /// `Some(Some(ts))` resolves the commitment and cancels open `inbox_for`-linked inbox nodes;
    /// `Some(None)` reopens it (`null`); `None` leaves it unchanged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub resolved_at_ms: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
}

/// Updates canonical `cos.commitment` `snoozed_until_ms` / `resolved_at_ms` and `status:*` tag;
/// when resolved, atomically cancels any open `inbox` node linked via `inbox_for` and clears waits.
pub fn handle_cos_commitment_update(
    store: &dyn StoreBackend,
    req: &CosCommitmentUpdateReq,
    now_ms: i64,
) -> Result<CosControlResp, CosError> {
    handle_cos_commitment_update_with_wait_tag_filter(store, req, now_ms, None)
}

/// Same as [`handle_cos_commitment_update`], stripping tags matched by `is_wait_tag` in the same
/// commit when clearing waits on a resolved commitment and its linked inbox nodes.
pub fn handle_cos_commitment_update_with_wait_tag_filter(
    store: &dyn StoreBackend,
    req: &CosCommitmentUpdateReq,
    now_ms: i64,
    is_wait_tag: Option<WaitTagPredicate>,
) -> Result<CosControlResp, CosError> {
    let caller = require_human_directive_parts(&req.caller_principal, req.provenance)?;
    let cid = require_field(Some(req.commitment_id.as_str()), "commitment_id")?;
    let node = read_live_node(store, cid)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            cid,
            format!("cos.commitment '{cid}' not found"),
        )
    })?;
    if !has_tag_ci(&node, NODE_KIND_COMMITMENT) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            cid,
            format!("node '{cid}' is not a {NODE_KIND_COMMITMENT}"),
        ));
    }
    check_expected_version(&node, req.expected_version)?;
    let eff_now = if now_ms > 0 { now_ms } else { store.now_ms() };
    if let Some(Some(ts)) = req.snoozed_until_ms {
        if ts <= 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "snoozed_until_ms",
                format!("snoozed_until_ms must be positive, got {ts}"),
            ));
        }
        if eff_now > 0 {
            let max_ts = eff_now.saturating_add(MAX_COS_SNOOZE_HORIZON_MS);
            if ts > max_ts {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    "snoozed_until_ms",
                    format!("snoozed_until_ms {ts} exceeds maximum 365-day horizon ({max_ts})"),
                ));
            }
        }
    }
    if let Some(Some(ts)) = req.resolved_at_ms {
        if ts <= 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "resolved_at_ms",
                format!("resolved_at_ms must be positive, got {ts}"),
            ));
        }
    }
    let next_resolved = match req.resolved_at_ms {
        Some(v) => v,
        None => node.body.get("resolved_at_ms").and_then(Value::as_i64),
    };
    let next_snoozed = if next_resolved.is_some() && req.snoozed_until_ms.is_none() {
        None
    } else {
        match req.snoozed_until_ms {
            Some(v) => v,
            None => node.body.get("snoozed_until_ms").and_then(Value::as_i64),
        }
    };
    let next_status = if next_resolved.is_some() {
        "resolved"
    } else if next_snoozed.is_some_and(|ts| ts > eff_now) {
        "snoozed"
    } else {
        "open"
    };
    let mut patch = Map::new();
    if req.resolved_at_ms.is_some() {
        patch.insert(
            "resolved_at_ms".into(),
            next_resolved.map_or(Value::Null, Value::from),
        );
    }
    if req.snoozed_until_ms.is_some()
        || (next_resolved.is_some()
            && node
                .body
                .get("snoozed_until_ms")
                .is_some_and(|v| !v.is_null()))
    {
        patch.insert(
            "snoozed_until_ms".into(),
            next_snoozed.map_or(Value::Null, Value::from),
        );
    }
    patch.insert("updated_at_ms".into(), Value::from(eff_now.max(0)));

    let mut pre = vec![Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    }];
    let mut ops = vec![CommitOp::PatchNode {
        id: node.id.clone(),
        patch: Value::Object(patch),
        actor: caller.clone(),
    }];
    append_status_tag_ops(&node, next_status, &caller, &mut ops);
    let mut touched_ids = vec![node.id.clone()];

    if next_resolved.is_some() {
        append_clear_waits_ops(store, &node, &caller, "resolved", is_wait_tag, false, &mut ops)?;
        let close_reason = req
            .reason
            .as_deref()
            .map(|r| truncate_text(r.trim(), MAX_DESCRIPTION_BYTES))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "commitment resolved".to_string());
        let dst = Handle::Node(node.id.clone()).as_str();
        let edges = store
            .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_INBOX_FOR))
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, &node.id, msg))?;
        let mut seen = BTreeSet::new();
        for edge in edges.into_iter().take(MAX_COCKPIT_QUERY_LIMIT) {
            if !seen.insert(edge.src.clone()) {
                continue;
            }
            if let Some(inbox_node) = read_live_node(store, &edge.src)? {
                if append_cancel_pending_inbox_ops(
                    store,
                    &inbox_node,
                    &caller,
                    &close_reason,
                    eff_now,
                    is_wait_tag,
                    (&mut pre, &mut ops),
                )? {
                    touched_ids.push(inbox_node.id);
                }
            }
        }
    }

    let detail = json!({
        "commitment_id": node.id,
        "status": next_status,
        "resolved_at_ms": next_resolved,
        "snoozed_until_ms": next_snoozed,
    });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_COMMITMENT_UPDATED.to_string(),
        actor: caller.clone(),
        target: format!("node:{}", node.id),
        payload: detail.clone(),
    });
    let meta = directive_meta_for(req.client_op_id.as_deref())?;
    let res = store
        .commit_with_meta(&caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(cid, err))?;
    let op_id = req
        .client_op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("cos-commit-{}", res.head_seq));
    Ok(CosControlResp {
        ok: true,
        action: CMD_COS_COMMITMENT_UPDATE.to_string(),
        changed: true,
        receipt: ProofReceipt {
            op_id,
            store_seq: res.head_seq,
            door: DoorClass::TwoWay,
            actor: caller,
            touched_ids,
            undo: None,
        },
        detail,
    })
}

fn cmd_err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg.into())
}

fn cmd_err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg.into())
}

fn cmd_err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg.into())
}

fn map_cos_cmd_err(err: CosError) -> AgentCommandError {
    match err.code {
        CosErrorCode::ApprovalRequired
        | CosErrorCode::PolicyViolation
        | CosErrorCode::TaintBlocked
        | CosErrorCode::IfcViolation => cmd_err_approval(err.to_string()),
        CosErrorCode::InvalidField | CosErrorCode::OutOfBounds | CosErrorCode::ParseError => {
            cmd_err_invalid(err.to_string())
        }
        CosErrorCode::CasConflict => AgentCommandError::new(E_HANDLER_FAILED, err.to_string())
            .with_details(json!({ "status": 409, "code": "conflict" })),
        CosErrorCode::NotFound => AgentCommandError::new(E_HANDLER_FAILED, err.to_string())
            .with_details(json!({ "status": 404, "code": "not_found" })),
        _ => cmd_err_failed(err.to_string()),
    }
}

fn actor_node_revoked(node: &Node) -> bool {
    node.deleted || REVOKED_NODE_TAGS.iter().any(|t| has_tag_ci(node, t))
}

fn verify_active_human_directive(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<String, AgentCommandError> {
    let clean = principal.trim();
    if !is_human_principal(clean) {
        return Err(cmd_err_approval(format!(
            "cos command requires a canonical human:* principal (got '{clean}')"
        )));
    }
    let exact = store
        .node_get(clean)
        .map_err(|e| cmd_err_approval(format!("actor lookup failed: {e}")))?;
    let lower_id = clean.to_ascii_lowercase();
    let lower = if lower_id != clean {
        store
            .node_get(&lower_id)
            .map_err(|e| cmd_err_approval(format!("actor lookup failed: {e}")))?
    } else {
        None
    };
    if exact.as_ref().is_some_and(actor_node_revoked)
        || lower.as_ref().is_some_and(actor_node_revoked)
    {
        return Err(cmd_err_approval(format!("human actor '{clean}' is revoked")));
    }
    if let Some(auth) = resolve_store_members_caller_auth(store, clean)
        .map_err(|e| cmd_err_approval(format!("store_members lookup failed: {e}")))?
    {
        if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || auth.privilege != CommitPrivilege::Owner
            || auth.provenance != Some(CommitProvenance::Directive)
        {
            return Err(cmd_err_approval(format!(
                "human actor '{clean}' lacks active Owner directive authority"
            )));
        }
        return Ok(clean.to_string());
    }
    let multi_user = is_effective_multi_user_backend(store)
        .map_err(|e| cmd_err_approval(format!("tenancy lookup failed: {e}")))?;
    if multi_user {
        let is_owner = exact.as_ref().is_some_and(|n| has_tag_ci(n, "role:owner"));
        if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || !is_owner {
            return Err(cmd_err_approval(format!(
                "human actor '{clean}' is not an active Owner in multi-user store"
            )));
        }
    }
    Ok(clean.to_string())
}

fn verify_cos_command_caller(
    ctx: &CommandContext,
    store: &dyn StoreBackend,
    params: &Value,
    require_one_way: bool,
) -> Result<String, AgentCommandError> {
    let raw = store
        .node_get(&ctx.command_id)
        .map_err(|e| cmd_err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| cmd_err_approval(format!("command '{}' not found", ctx.command_id)))?;
    if has_tag_ci(&raw, TAG_ORIGIN_EXTERNAL_STORE) {
        return Err(cmd_err_approval(format!(
            "command '{}' has untrusted external-store origin",
            ctx.command_id
        )));
    }
    let cmd = AgentCommandNode::from_node_and_edges(&raw, &[]).map_err(cmd_err_invalid)?;
    if cmd.op != ctx.op || cmd.door != ctx.door {
        return Err(cmd_err_approval(format!(
            "command '{}' op/door mismatch with execution context",
            ctx.command_id
        )));
    }
    if require_one_way || ctx.door == DoorClass::OneWay {
        if ctx.door != DoorClass::OneWay || cmd.door != DoorClass::OneWay {
            return Err(cmd_err_approval(format!(
                "command '{}' op '{}' requires door='one_way'",
                cmd.id, ctx.op
            )));
        }
        verify_one_way_approval_backend(store, &cmd, ctx.now_ms)?;
        let appr = cmd
            .approval
            .as_ref()
            .ok_or_else(|| cmd_err_approval("missing verified human approval"))?;
        let approved_by = verify_active_human_directive(store, &appr.approved_by)?;
        let raw_ref = appr.approval_ref.trim();
        let lookup_id = raw_ref.strip_prefix("node:").unwrap_or(raw_ref);
        let ref_is_store_node = raw_ref.starts_with("inbox:")
            || raw_ref.starts_with("approval:")
            || raw_ref.starts_with("node:");
        if let Some(anode) = store
            .node_get(lookup_id)
            .map_err(|e| cmd_err_approval(format!("approval node lookup failed: {e}")))?
        {
            let op_pinned = anode
                .body
                .get("op")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if op_pinned != Some(ctx.op.as_str()) {
                return Err(cmd_err_approval(format!(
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
                    cmd_err_approval(format!(
                        "approval node '{lookup_id}' missing mandatory params_sha256 pin"
                    ))
                })?;
            if !psha.eq_ignore_ascii_case(&expected_sha) {
                return Err(cmd_err_approval(format!(
                    "approval node '{lookup_id}' params_sha256 mismatch"
                )));
            }
        } else if ref_is_store_node || !is_human_principal(&cmd.owner) {
            return Err(cmd_err_approval(format!(
                "missing required Store approval node '{lookup_id}'"
            )));
        }
        Ok(approved_by)
    } else {
        verify_active_human_directive(store, &cmd.owner)
    }
}

fn sanitize_cos_params(
    ctx: &CommandContext,
    params: &Value,
) -> Result<Map<String, Value>, AgentCommandError> {
    let mut obj = params
        .as_object()
        .cloned()
        .ok_or_else(|| cmd_err_invalid("cos command params must be a JSON object"))?;
    if let Some(prov) = obj.remove("provenance") {
        if !prov.is_null() {
            let parsed = prov
                .as_str()
                .and_then(CommitProvenance::parse)
                .unwrap_or(CommitProvenance::UntrustedData);
            if parsed != CommitProvenance::Directive {
                return Err(cmd_err_approval(format!(
                    "cos command rejects non-directive provenance '{}'",
                    parsed.as_str()
                )));
            }
        }
    }
    for key in ["caller_principal", "store_path", "http_envelope", "store_id", "store"] {
        obj.remove(key);
    }
    if !obj.contains_key("client_op_id") {
        if let Some(ref cid) = ctx.client_op_id {
            obj.insert("client_op_id".into(), Value::String(cid.clone()));
        }
    }
    Ok(obj)
}

/// `cos.control` [`CommandHandler`] (`DoorClass::TwoWay`, elevating to `DoorClass::OneWay` with
/// verified `OneWayApproval` for `approve_draft` and `cancel_run`).
#[derive(Clone, Copy, Default)]
pub struct CosControlCommandHandler {
    is_wait_tag: Option<WaitTagPredicate>,
}

impl CommandHandler for CosControlCommandHandler {
    fn op(&self) -> &str {
        CMD_COS_CONTROL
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
            let store = resolve_command_backend(&ctx.store);
            let mut obj = sanitize_cos_params(ctx, &params)?;
            let action_val = obj
                .get("action")
                .cloned()
                .ok_or_else(|| cmd_err_invalid("cos.control requires 'action'"))?;
            let action: CosControlAction = serde_json::from_value(action_val)
                .map_err(|e| cmd_err_invalid(format!("invalid cos.control action: {e}")))?;
            if let Some(target_ref) = obj.remove("target_ref") {
                match action {
                    CosControlAction::ApproveDraft
                    | CosControlAction::RejectDraft
                    | CosControlAction::EditDraft => {
                        obj.entry("draft_id").or_insert(target_ref);
                    }
                    CosControlAction::PauseRun
                    | CosControlAction::ResumeRun
                    | CosControlAction::CancelRun
                    | CosControlAction::ResetBreaker
                    | CosControlAction::KickRun => {
                        obj.entry("run_id").or_insert(target_ref);
                    }
                    CosControlAction::PauseScope | CosControlAction::ResumeScope => {
                        obj.entry("scope_id").or_insert(target_ref);
                    }
                }
            }
            let caller = verify_cos_command_caller(
                ctx,
                store.as_ref(),
                &params,
                action.door() == DoorClass::OneWay,
            )?;
            obj.insert("caller_principal".into(), Value::String(caller));
            obj.insert(
                "provenance".into(),
                Value::String(CommitProvenance::Directive.as_str().to_string()),
            );
            let req: CosControlReq = serde_json::from_value(Value::Object(obj))
                .map_err(|e| cmd_err_invalid(format!("invalid cos.control params: {e}")))?;
            let now_ms = if ctx.now_ms > 0 {
                ctx.now_ms
            } else {
                store.now_ms()
            };
            let resp = handle_cos_control_with_wait_tag_filter(
                store.as_ref(),
                &req,
                now_ms,
                self.is_wait_tag,
            )
            .map_err(map_cos_cmd_err)?;
            serde_json::to_value(resp)
                .map_err(|e| cmd_err_failed(format!("encode cos.control resp: {e}")))
        })
    }
}

/// `cos.commitment.update` [`CommandHandler`] (`DoorClass::TwoWay`).
#[derive(Clone, Copy, Default)]
pub struct CosCommitmentUpdateCommandHandler {
    is_wait_tag: Option<WaitTagPredicate>,
}

impl CommandHandler for CosCommitmentUpdateCommandHandler {
    fn op(&self) -> &str {
        CMD_COS_COMMITMENT_UPDATE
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
            let store = resolve_command_backend(&ctx.store);
            let mut obj = sanitize_cos_params(ctx, &params)?;
            if let Some(target_ref) = obj.remove("target_ref") {
                obj.entry("commitment_id").or_insert(target_ref);
            }
            let caller = verify_cos_command_caller(ctx, store.as_ref(), &params, false)?;
            obj.insert("caller_principal".into(), Value::String(caller));
            obj.insert(
                "provenance".into(),
                Value::String(CommitProvenance::Directive.as_str().to_string()),
            );
            let req: CosCommitmentUpdateReq = serde_json::from_value(Value::Object(obj))
                .map_err(|e| cmd_err_invalid(format!("invalid cos.commitment.update params: {e}")))?;
            let now_ms = if ctx.now_ms > 0 {
                ctx.now_ms
            } else {
                store.now_ms()
            };
            let resp = handle_cos_commitment_update_with_wait_tag_filter(
                store.as_ref(),
                &req,
                now_ms,
                self.is_wait_tag,
            )
            .map_err(map_cos_cmd_err)?;
            serde_json::to_value(resp)
                .map_err(|e| cmd_err_failed(format!("encode cos.commitment.update resp: {e}")))
        })
    }
}

/// Registers `cos.control` and `cos.commitment.update` [`CommandHandler`]s on `registry`.
pub fn register_cos_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
) -> Result<(), String> {
    registry.register(Arc::new(CosControlCommandHandler::default()))?;
    registry.register(Arc::new(CosCommitmentUpdateCommandHandler::default()))?;
    Ok(())
}

/// Registers `cos.control` and `cos.commitment.update` [`CommandHandler`]s on `registry` with a
/// host-supplied [`WaitTagPredicate`] (e.g. from `packages/swarm`) for same-commit wait-tag
/// stripping.
pub fn register_cos_command_handlers_with_wait_tag_filter(
    registry: &mut dyn CommandHandlerRegistry,
    is_wait_tag: WaitTagPredicate,
) -> Result<(), String> {
    registry.register(Arc::new(CosControlCommandHandler {
        is_wait_tag: Some(is_wait_tag),
    }))?;
    registry.register(Arc::new(CosCommitmentUpdateCommandHandler {
        is_wait_tag: Some(is_wait_tag),
    }))?;
    Ok(())
}
