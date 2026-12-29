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
    CosError, CosErrorCode, CMD_COS_DRAFT_EXECUTE, COS_CONTROL_ENDPOINT, COS_NAMESPACE,
    DEFAULT_MAX_CONSECUTIVE_ERRORS, DEFAULT_MAX_REACTION_ROWS, EVENT_DRAFT_RESOLVED,
    EVENT_LOOP_CONTROL, MAX_DESCRIPTION_BYTES, MAX_TEXT_BYTES, PAUSE_REASON_MANUAL,
    TABLE_COS_BUDGET_LEDGER, TABLE_COS_TIMERS,
};
use impromptu_core::state::{
    is_human_principal, sha256_hex_json, validate_client_op_id, AgentCommandSpec, CommitMeta,
    CommitOp, CommitProvenance, Handle, Node, OneWayApproval, Precondition, StoreBackend,
};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const ATTENTION_TAG_PREFIX: &str = "attention:";
const POLICY_NODE_TAG: &str = "policy";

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

fn require_human_directive(req: &CosControlReq) -> Result<String, CosError> {
    if req.provenance != CommitProvenance::Directive {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "provenance",
            format!(
                "cos/control requires verified human 'directive' provenance (got '{}')",
                req.provenance.as_str()
            ),
        ));
    }
    let caller = req.caller_principal.trim();
    if caller != req.caller_principal || !is_human_principal(caller) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "caller_principal",
            format!(
                "cos/control caller '{}' must be a canonical human:* principal",
                req.caller_principal
            ),
        ));
    }
    Ok(caller.to_string())
}

fn directive_meta(req: &CosControlReq) -> Result<CommitMeta, CosError> {
    let client_op_id = match req.client_op_id.as_deref() {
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
            loaded.run.next_due_at_ms = None;
            loaded.run.pause_reason = None;
            loaded.run.pending_draft_id = None;
            loaded.run.updated_at_ms = now_ms;
            loaded.runtime.pending_wait = None;
            loaded.runtime.pending_human = None;
            loaded.runtime.pre_pause_status = None;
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
        receipt: make_receipt(req, caller, res.head_seq, vec![run_id.to_string()], undo),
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

fn handle_draft_action(
    store: &dyn StoreBackend,
    req: &CosControlReq,
    caller: &str,
    now_ms: i64,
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
    remove_attention_tags(&inbox_node, caller, &mut ops);
    append_status_tag_ops(&inbox_node, inbox_status, caller, &mut ops);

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
    let caller = require_human_directive(req)?;
    match req.action {
        CosControlAction::PauseScope => handle_scope_toggle(store, req, &caller, true),
        CosControlAction::ResumeScope => handle_scope_toggle(store, req, &caller, false),
        CosControlAction::PauseRun
        | CosControlAction::ResumeRun
        | CosControlAction::CancelRun
        | CosControlAction::ResetBreaker
        | CosControlAction::KickRun => handle_run_action(store, req, &caller, now_ms),
        CosControlAction::ApproveDraft
        | CosControlAction::RejectDraft
        | CosControlAction::EditDraft => handle_draft_action(store, req, &caller, now_ms),
    }
}
