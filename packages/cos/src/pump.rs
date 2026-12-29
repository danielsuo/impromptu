//! Fenced `LeaseGraphNode` loop engine, single multiplexed `imp-cos-pump`
//! thread, `PauseForHuman` -> `cos.draft` + `inbox` + `agent_command` +
//! `verify_one_way_approval` 2-phase actuator, and [`CosProtocol`]
//! (`impromptu_core::protocol::Protocol`).

use crate::catalog::{
    append_status_tag_ops, has_exact_status, read_cos_scope_policy, read_live_node,
    read_nodes_by_tag, read_outgoing_edges, request_meta, CatalogStatus, CosScopePolicySnapshot,
    LoadedLoopDef,
};
use crate::control::{
    append_arm_timer_op, append_resume_run_timers_ops, append_timer_status_ops, decode_run_status,
    load_loop_def, load_run, CosControlReq, LoadedRun,
};
use crate::event::{derive_watermark_pk, validate_key, CausationMeta};
use crate::ingress::{CoalescedWake, CosIngress, CosIngressConfig, FlushOpts};
use crate::loop_sm::{
    add_delay_ms, build_draft_command_params, derive_draft_client_op_id, derive_timer_id,
    evaluate_edge_step, evaluate_transition, failure_backoff_ms, loop_run_id, pump_lease_id,
    reserve_agent_child_budget, run_lease_id, truncate_text, validate_agent_step_tools,
    ChildBudgetRequest, CosAgentToolPolicy, CosDraft, CosLoopRun, DraftDecision, LoopOutcome,
    LoopRunStatus, LoopTransition, PendingHuman, RunRuntimeState, StagedDraftPlan, StepError,
    StepFailureKind, StepOutput, StepUsage, TransitionContext, TransitionDecision,
};
use crate::manifest::{
    ActingMode, ActuateDraftStep, AgentContextMode, AgentStep, LoopCardinality, LoopStep, ProbeStep,
};
use crate::tables::{
    cos_coalesce_spec, ensure_cos_tables, map_commit_err, req_text, table_get, table_version_pre,
    try_read_armed_timers, try_table_query, CosBudgetLedgerRow, CosTimer, CosTimerSpec,
    CosWatermark, TimerKind, TimerStatus,
};
use crate::{
    CosError, CosErrorCode, CMD_COS_DRAFT_EXECUTE, COS_LOOP_CONTROL_TOOL, COS_PUMP_THREAD_NAME,
    COS_STEP_RETURN_TOOL, DEFAULT_COS_LEASE_TTL_MS, DEFAULT_MAX_CONSECUTIVE_ERRORS,
    DEFAULT_MAX_STEPS_PER_TICK, EDGE_KIND_INBOX_FOR, EDGE_KIND_INSTANCE_OF, EDGE_KIND_STAGED_DRAFT,
    EVENT_DRAFT_RESOLVED, EVENT_DRAFT_STAGED, EVENT_LOOP_CONTROL, EVENT_LOOP_TRANSITION,
    EVENT_SCOPE_PAUSED, EVENT_STEP_SPAWN, EVENT_TIMER_DUE, EVENT_TRIGGER_FIRED,
    ID_PREFIX_LOOP_DEF, MAX_DESCRIPTION_BYTES, NODE_KIND_DRAFT, NODE_KIND_INBOX,
    NODE_KIND_LOOP_BINDING, NODE_KIND_LOOP_RUN, PAUSE_REASON_INACTIVITY, PAUSE_REASON_SCOPE_PAUSED,
    ROLLING_24H_WINDOW_MS, STATUS_PAUSED, TABLE_COS_BUDGET_LEDGER, TABLE_COS_TIMERS,
    TABLE_COS_WATERMARKS, TAG_PREFIX_COS_PKG, TAG_PREFIX_COS_SCOPE,
};
use impromptu_core::lock_or_recover;
use impromptu_core::protocol::{Action, Binding, Event, Protocol, ScopeBudget};
use impromptu_core::state::{
    clamp_lease_ttl_ms, is_human_principal, parse_lease_node_id, sha256_hex_json, validate_boot_id,
    AgentCommandError, AgentCommandNode, AgentCommandStatus, BackendOneWayApprovalVerifier,
    CommitError, CommitMeta, CommitOp, CommitProvenance, CommitResult, Handle, LeaseGraphNode,
    Node, OneWayApprovalVerifier, OpCompletion, OpReserveResult, OpStatusKind, Precondition,
    StoreBackend, TableQuery, EDGE_COMMAND_ASSIGNED_TO, E_EXECUTION_UNKNOWN, LEASE_COMPLETED_TAG,
    LEASE_NODE_KIND,
};
use impromptu_core::tool::{DoorClass, ToolSpec};
use impromptu_core::types::{AgentId, TrustClass};
use schemars::schema_for;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

const PROTOCOL_MD: &str = include_str!("../protocol/PROTOCOL.md");
const SYSTEM_MAINTENANCE_NODE_ID: &str = "system:maintenance";
const DEFAULT_POLL_INTERVAL_MS: u64 = 500;
const DEFAULT_FLUSH_LIMIT: usize = 64;
const DEFAULT_COORDINATOR_AGENT_ID: &str = "coordinator";
const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
const ATTENTION_DECISION: &str = "decision";
const ATTENTION_DECISION_TAG: &str = "attention:decision";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaintenanceModeWire {
    #[default]
    Live,
    Draining,
}

#[derive(Debug, Deserialize)]
struct MaintenanceStateWire {
    #[serde(default)]
    mode: MaintenanceModeWire,
}

/// Returns `true` when `system:maintenance` is `draining` (fails closed on
/// read or parse error; returns `false` when absent or deleted).
pub fn is_maintenance_draining(store: &dyn StoreBackend) -> bool {
    let node = match read_live_node(store, SYSTEM_MAINTENANCE_NODE_ID) {
        Ok(Some(n)) => n,
        Ok(None) => return false,
        Err(_) => return true,
    };
    match serde_json::from_value::<MaintenanceStateWire>(node.body) {
        Ok(st) => matches!(st.mode, MaintenanceModeWire::Draining),
        Err(_) => true,
    }
}

/// Verified snapshot of a held `lease:cos:*` [`LeaseGraphNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedLease {
    pub lease_id: String,
    pub version: u64,
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
}

impl ClaimedLease {
    pub fn precondition(&self) -> Precondition {
        Precondition::NodeVersion {
            id: self.lease_id.clone(),
            expected: self.version,
        }
    }

    fn from_node(node: &Node) -> Result<Self, CosError> {
        let body: LeaseGraphNode = serde_json::from_value(node.body.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                format!("invalid lease body: {err}"),
            )
        })?;
        Ok(Self {
            lease_id: node.id.clone(),
            version: node.version,
            holder_principal: body.holder_principal,
            holder_boot_id: body.holder_boot_id,
            fencing_token: body.fencing_token,
            acquired_at_ms: body.acquired_at_ms,
            expires_at_ms: body.expires_at_ms,
            ttl_ms: body.ttl_ms,
        })
    }

    fn release_op(&self, actor: &str) -> CommitOp {
        CommitOp::PatchNode {
            id: self.lease_id.clone(),
            patch: json!({
                "holder_principal": self.holder_principal,
                "holder_boot_id": "",
                "fencing_token": self.fencing_token,
                "acquired_at_ms": self.acquired_at_ms,
                "expires_at_ms": 0,
                "ttl_ms": self.ttl_ms,
            }),
            actor: actor.to_string(),
        }
    }
}

enum LeasePlan {
    AlreadyFresh(ClaimedLease),
    HeldByOther,
    Write {
        pre: Precondition,
        op: CommitOp,
        fencing_token: u64,
    },
}

fn plan_lease_claim(
    store: &dyn StoreBackend,
    lease_id: &str,
    actor: &str,
    boot_id: &str,
    ttl_ms: i64,
    now_ms: i64,
    allow_same_boot_renew: bool,
) -> Result<LeasePlan, CosError> {
    parse_lease_node_id(lease_id)
        .map_err(|msg| CosError::at(CosErrorCode::InvalidField, lease_id, msg))?;
    let ttl = clamp_lease_ttl_ms(Some(ttl_ms));
    let Some(node) = read_live_node(store, lease_id)? else {
        let body = serde_json::to_value(LeaseGraphNode {
            holder_principal: actor.to_string(),
            holder_boot_id: boot_id.to_string(),
            fencing_token: 1,
            acquired_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl),
            ttl_ms: ttl,
            completed_at_ms: None,
        })
        .map_err(|err| CosError::at(CosErrorCode::ParseError, lease_id, err.to_string()))?;
        return Ok(LeasePlan::Write {
            pre: Precondition::NodeVersion {
                id: lease_id.to_string(),
                expected: 0,
            },
            op: CommitOp::PutNode {
                id: Some(lease_id.to_string()),
                tags: vec![LEASE_NODE_KIND.to_string()],
                owner: actor.to_string(),
                body,
            },
            fencing_token: 1,
        });
    };
    if node.has_tag(LEASE_COMPLETED_TAG) {
        return Ok(LeasePlan::HeldByOther);
    }
    let prev = ClaimedLease::from_node(&node)?;
    let is_live = !prev.holder_boot_id.is_empty() && now_ms < prev.expires_at_ms;
    if is_live {
        let same_holder = prev.holder_principal == actor && prev.holder_boot_id == boot_id;
        if !same_holder || !allow_same_boot_renew {
            return Ok(LeasePlan::HeldByOther);
        }
        let renew_at = prev.expires_at_ms.saturating_sub(prev.ttl_ms / 2);
        if now_ms < renew_at {
            return Ok(LeasePlan::AlreadyFresh(prev));
        }
        let token = prev.fencing_token;
        return Ok(LeasePlan::Write {
            pre: prev.precondition(),
            op: CommitOp::PatchNode {
                id: lease_id.to_string(),
                patch: json!({
                    "holder_principal": actor,
                    "holder_boot_id": boot_id,
                    "fencing_token": token,
                    "acquired_at_ms": prev.acquired_at_ms,
                    "expires_at_ms": now_ms.saturating_add(ttl),
                    "ttl_ms": ttl,
                }),
                actor: actor.to_string(),
            },
            fencing_token: token,
        });
    }
    let next_token = prev.fencing_token.checked_add(1).ok_or_else(|| {
        CosError::at(
            CosErrorCode::OutOfBounds,
            lease_id,
            "lease fencing_token overflow",
        )
    })?;
    Ok(LeasePlan::Write {
        pre: prev.precondition(),
        op: CommitOp::PatchNode {
            id: lease_id.to_string(),
            patch: json!({
                "holder_principal": actor,
                "holder_boot_id": boot_id,
                "fencing_token": next_token,
                "acquired_at_ms": now_ms,
                "expires_at_ms": now_ms.saturating_add(ttl),
                "ttl_ms": ttl,
            }),
            actor: actor.to_string(),
        },
        fencing_token: next_token,
    })
}

fn find_committed_node(
    store: &dyn StoreBackend,
    res: &CommitResult,
    id: &str,
) -> Result<Node, CosError> {
    if let Some(n) = res.nodes.iter().rev().find(|n| n.id == id && !n.deleted) {
        return Ok(n.clone());
    }
    read_live_node(store, id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::StoreError,
            id,
            format!("committed node '{id}' missing on read-back"),
        )
    })
}

/// Configuration for [`CosLoopEngine`] and its single multiplexed pump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CosPumpConfig {
    pub actor: String,
    pub boot_id: String,
    pub store_uid: String,
    pub pump_lease_ttl_ms: i64,
    pub run_lease_ttl_ms: i64,
    pub max_steps_per_tick: usize,
    pub max_consecutive_errors: u32,
    pub agent_child_max_tokens: Option<i64>,
    pub poll_interval: Duration,
    pub tool_policy: CosAgentToolPolicy,
}

impl CosPumpConfig {
    pub fn new(
        actor: impl Into<String>,
        boot_id: impl Into<String>,
        store_uid: impl Into<String>,
    ) -> Self {
        Self {
            actor: actor.into(),
            boot_id: boot_id.into(),
            store_uid: store_uid.into(),
            pump_lease_ttl_ms: DEFAULT_COS_LEASE_TTL_MS,
            run_lease_ttl_ms: DEFAULT_COS_LEASE_TTL_MS,
            max_steps_per_tick: DEFAULT_MAX_STEPS_PER_TICK,
            max_consecutive_errors: DEFAULT_MAX_CONSECUTIVE_ERRORS,
            agent_child_max_tokens: None,
            poll_interval: Duration::from_millis(DEFAULT_POLL_INTERVAL_MS),
            tool_policy: CosAgentToolPolicy::fail_closed_preset(),
        }
    }

    pub fn validate(&self) -> Result<(), CosError> {
        validate_key(&self.actor, "actor")?;
        validate_boot_id(&self.boot_id)
            .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "boot_id", msg))?;
        let _ = pump_lease_id(&self.store_uid)?;
        if self.max_steps_per_tick == 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "max_steps_per_tick",
                "max_steps_per_tick must be >= 1",
            ));
        }
        if !(1..=DEFAULT_MAX_CONSECUTIVE_ERRORS).contains(&self.max_consecutive_errors) {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "max_consecutive_errors",
                format!(
                    "max_consecutive_errors must be in 1..={DEFAULT_MAX_CONSECUTIVE_ERRORS} (got {})",
                    self.max_consecutive_errors
                ),
            ));
        }
        self.tool_policy.validate()?;
        Ok(())
    }
}

/// Request to create (or idempotently locate) a `cos.loop_run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRunRequest {
    pub scope_id: String,
    pub binding_id: String,
    pub loop_def_id: String,
    pub subject_key: Option<String>,
    pub initial_trust_class: TrustClass,
    pub causation: Option<CausationMeta>,
}

/// Request passed to [`CosStepExecutor::execute_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeStepRequest {
    pub run_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub loop_id: String,
    pub acting_mode: ActingMode,
    pub step: ProbeStep,
    pub run: CosLoopRun,
    pub fencing_token: u64,
}

/// Request passed to [`CosStepExecutor::execute_agent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStepRequest {
    pub run_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub loop_id: String,
    pub acting_mode: ActingMode,
    pub context_mode: AgentContextMode,
    pub step: AgentStep,
    pub allowed_tools: Vec<String>,
    pub tool_policy: CosAgentToolPolicy,
    pub child_budget: ScopeBudget,
    pub run: CosLoopRun,
    pub fencing_token: u64,
}

/// Request passed to [`CosStepExecutor::execute_actuate_draft`] strictly after
/// `verify_one_way_approval` and 2-phase `op_dedupe` reservation succeed.
#[derive(Debug, Clone, PartialEq)]
pub struct ActuateDraftRequest {
    pub run_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub loop_id: String,
    pub step: ActuateDraftStep,
    pub draft_id: String,
    pub draft: CosDraft,
    pub command: AgentCommandNode,
    pub client_op_id: String,
    pub approved_by: String,
    pub execution_door: DoorClass,
    pub fencing_token: u64,
}

/// Successful output of [`CosStepExecutor::execute_actuate_draft`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActuateOutput {
    pub transition: LoopTransition,
    #[serde(default)]
    pub result: Value,
    #[serde(default)]
    pub usage: StepUsage,
}

/// Host-supplied step execution callback invoked by the single CoS pump.
pub trait CosStepExecutor: Send + Sync {
    fn execute_probe(&self, req: &ProbeStepRequest) -> Result<StepOutput, StepError>;
    fn execute_agent(&self, req: &AgentStepRequest) -> Result<StepOutput, StepError>;
    fn execute_actuate_draft(&self, req: &ActuateDraftRequest) -> Result<ActuateOutput, StepError>;
}

/// Fail-closed default executor that refuses unattended inline execution when
/// no host step runner is attached.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeferredStepExecutor;

impl CosStepExecutor for DeferredStepExecutor {
    fn execute_probe(&self, req: &ProbeStepRequest) -> Result<StepOutput, StepError> {
        Err(StepError::new(
            StepFailureKind::PolicyDenied,
            format!("no probe executor registered for tool '{}'", req.step.tool),
        ))
    }

    fn execute_agent(&self, req: &AgentStepRequest) -> Result<StepOutput, StepError> {
        Err(StepError::new(
            StepFailureKind::PolicyDenied,
            format!("no agent executor registered for step '{}'", req.step.id),
        ))
    }

    fn execute_actuate_draft(&self, req: &ActuateDraftRequest) -> Result<ActuateOutput, StepError> {
        Err(StepError::new(
            StepFailureKind::OneWayDenied,
            format!(
                "no actuate_draft executor registered for tool '{}'",
                req.step.target_tool
            ),
        ))
    }
}

/// Lease-fenced in-flight step claim returned by [`CosLoopEngine::claim_step`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedStep {
    pub run_id: String,
    pub run_node: Node,
    pub run: CosLoopRun,
    pub ledger: CosBudgetLedgerRow,
    pub runtime: RunRuntimeState,
    pub provider_pkg: String,
    pub loop_id: String,
    pub step: LoopStep,
    pub lease: ClaimedLease,
    pub pump_lease: Option<ClaimedLease>,
    pub policy: CosScopePolicySnapshot,
    pub child_split: Option<(ScopeBudget, ScopeBudget)>,
    pub allowed_agent_tools: Vec<String>,
    pub preflight_budget_error: Option<String>,
    pub(crate) loop_def: LoadedLoopDef,
}

/// Outcome of committing one claimed step.
#[derive(Debug, Clone, PartialEq)]
pub enum StepCommitOutcome {
    Committed {
        run_id: String,
        run_version: u64,
        status: LoopRunStatus,
        step: String,
        staged_draft_id: Option<String>,
        inbox_id: Option<String>,
        command_id: Option<String>,
        quiet: bool,
        actions: Vec<Action>,
    },
    /// `policy:scope:<scope_id>:cos` flipped to paused (or malformed) mid-step;
    /// the original CAS failed `PreconditionFailed` and the run was parked in
    /// `status:paused` without advancing or actuating.
    ParkedScopePaused {
        run_id: String,
        run_version: u64,
        policy_version: u64,
        actions: Vec<Action>,
    },
}

/// Outcome of routing one [`CoalescedWake`] through [`CosLoopEngine::deliver_wake`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeDeliveryOutcome {
    Started { run_id: String },
    Advanced { run_id: String, status: LoopRunStatus },
    AlreadyActive { run_id: String },
    DeferredScopePaused,
    PausedInactivity { run_id: String },
    IgnoredNoBinding,
    IgnoredUnmatched { run_id: String },
}

/// Summary of reconciling `policy:scope:<scope_id>:cos` for one Scope.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScopeSyncReport {
    pub paused_runs: Vec<String>,
    pub resumed_runs: Vec<String>,
    pub inactivity_paused_runs: Vec<String>,
    pub actions: Vec<Action>,
}

/// Summary of one [`CosLoopEngine::tick`] pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PumpTickReport {
    pub draining: bool,
    pub lease_held: bool,
    pub pump_fencing_token: Option<u64>,
    pub paused_runs: Vec<String>,
    pub resumed_runs: Vec<String>,
    pub wakes_delivered: usize,
    pub timers_fired: usize,
    pub steps_executed: usize,
    pub quiet_steps: usize,
    pub outcomes: Vec<StepCommitOutcome>,
    pub actions: Vec<Action>,
    pub errors: Vec<CosError>,
}

pub(crate) fn verify_binding_active(
    store: &dyn StoreBackend,
    binding_id: &str,
    scope_id: &str,
    loop_def: &LoadedLoopDef,
) -> Result<Node, CosError> {
    if matches!(
        loop_def.status,
        CatalogStatus::ProviderDisabled | CatalogStatus::Retired
    ) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            &loop_def.node_id,
            format!(
                "loop_def '{}' is '{}'",
                loop_def.node_id,
                loop_def.status.as_str()
            ),
        ));
    }
    let binding = read_live_node(store, binding_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::PolicyViolation,
            binding_id,
            format!("cos.loop_binding '{binding_id}' not found"),
        )
    })?;
    if binding.body.get("enabled") != Some(&Value::Bool(true)) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            binding_id,
            format!("cos.loop_binding '{binding_id}' is not enabled"),
        ));
    }
    if has_exact_status(&binding, CatalogStatus::PendingApproval.as_str())
        || has_exact_status(&binding, STATUS_PAUSED)
        || has_exact_status(&binding, CatalogStatus::Retired.as_str())
        || binding.body.get("paused") == Some(&Value::Bool(true))
    {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            binding_id,
            format!("cos.loop_binding '{binding_id}' is paused or pending_approval"),
        ));
    }
    if let Some(bs) = binding.body.get("scope_id").and_then(Value::as_str) {
        if bs != scope_id {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                binding_id,
                format!("binding scope_id '{bs}' != '{scope_id}'"),
            ));
        }
    }
    if let Some(bl) = binding.body.get("loop_def_id").and_then(Value::as_str) {
        if bl != loop_def.node_id {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                binding_id,
                format!("binding loop_def_id '{bl}' != '{}'", loop_def.node_id),
            ));
        }
    }
    let ring_gated = matches!(
        loop_def.provider_ring,
        Some(impromptu_core::pkg::TrustRing::Ring2 | impromptu_core::pkg::TrustRing::Ring3a)
    );
    if loop_def.status == CatalogStatus::PendingApproval || ring_gated {
        let approved = binding
            .body
            .get("approved_sha256")
            .and_then(Value::as_str);
        if approved != Some(loop_def.provider_sha256.as_str()) {
            return Err(CosError::at(
                CosErrorCode::ApprovalRequired,
                binding_id,
                format!(
                    "binding '{binding_id}' lacks matching approved_sha256 for loop '{}'",
                    loop_def.node_id
                ),
            ));
        }
    }
    Ok(binding)
}

fn is_inactive_past_limit(
    last_activity_ms: i64,
    inactivity_pause_days: u32,
    now_ms: i64,
) -> bool {
    let limit_ms = i64::from(inactivity_pause_days).saturating_mul(ROLLING_24H_WINDOW_MS);
    now_ms.saturating_sub(last_activity_ms) >= limit_ms
}

fn append_staged_draft_ops(
    plan: &StagedDraftPlan,
    run_id: &str,
    provider_pkg: &str,
    actor: &str,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), CosError> {
    let draft_body = serde_json::to_value(&plan.draft).map_err(|err| {
        CosError::at(CosErrorCode::ParseError, &plan.draft_id, err.to_string())
    })?;
    pre.push(Precondition::NodeVersion {
        id: plan.draft_id.clone(),
        expected: 0,
    });
    pre.push(Precondition::NodeVersion {
        id: plan.inbox_id.clone(),
        expected: 0,
    });
    ops.push(CommitOp::PutNode {
        id: Some(plan.draft_id.clone()),
        tags: vec![
            NODE_KIND_DRAFT.to_string(),
            format!("{TAG_PREFIX_COS_SCOPE}{}", plan.draft.scope_id),
            format!("{TAG_PREFIX_COS_PKG}{provider_pkg}"),
        ],
        owner: actor.to_string(),
        body: draft_body,
    });
    ops.push(CommitOp::PutEdge {
        actor: actor.to_string(),
        src: run_id.to_string(),
        dst: Handle::Node(plan.draft_id.clone()),
        kind: Some(EDGE_KIND_STAGED_DRAFT.to_string()),
    });

    let mut inbox_map = Map::new();
    inbox_map.insert(
        "inbox_kind".into(),
        Value::String(INBOX_KIND_DECISION_REQUEST.into()),
    );
    inbox_map.insert("status".into(), Value::String("pending".into()));
    inbox_map.insert(
        "attention_reason".into(),
        Value::String(ATTENTION_DECISION.into()),
    );
    inbox_map.insert(
        "blocked_kind".into(),
        Value::String(INBOX_KIND_DECISION_REQUEST.into()),
    );
    inbox_map.insert("command_id".into(), Value::String(plan.command_id.clone()));
    inbox_map.insert("op".into(), Value::String(CMD_COS_DRAFT_EXECUTE.into()));
    inbox_map.insert(
        "params_sha256".into(),
        Value::String(plan.params_sha256.clone()),
    );
    inbox_map.insert("draft_id".into(), Value::String(plan.draft_id.clone()));
    inbox_map.insert("loop_run_id".into(), Value::String(run_id.to_string()));
    inbox_map.insert(
        "scope_id".into(),
        Value::String(plan.draft.scope_id.clone()),
    );
    inbox_map.insert(
        "target_tool".into(),
        Value::String(plan.draft.target_tool.clone()),
    );
    inbox_map.insert(
        "payload_sha256".into(),
        Value::String(plan.draft.payload_sha256.clone()),
    );
    inbox_map.insert(
        "preview_summary".into(),
        Value::String(plan.draft.preview_summary.clone()),
    );
    inbox_map.insert(
        "approver_principal".into(),
        Value::String(plan.draft.approver_principal.clone()),
    );
    inbox_map.insert(
        "execution_door".into(),
        Value::String(DoorClass::OneWay.as_str().into()),
    );
    inbox_map.insert(
        "hwm_trust_class".into(),
        serde_json::to_value(plan.draft.hwm_trust_class).map_err(|err| {
            CosError::at(CosErrorCode::ParseError, "hwm_trust_class", err.to_string())
        })?,
    );
    inbox_map.insert(
        "on_approve".into(),
        Value::String(plan.pending.on_approve.clone()),
    );
    inbox_map.insert(
        "on_reject".into(),
        Value::String(plan.pending.on_reject.clone()),
    );
    if let Some(ref on_edit) = plan.pending.on_edit {
        inbox_map.insert("on_edit".into(), Value::String(on_edit.clone()));
    }
    // Omit `expires_at_ms` when absent: `verify_one_way_approval_backend`
    // rejects non-integer (including null) `expires_at_ms`.
    if let Some(exp_ms) = plan.draft.expires_at_ms {
        inbox_map.insert("expires_at_ms".into(), Value::from(exp_ms));
    }

    ops.push(CommitOp::PutNode {
        id: Some(plan.inbox_id.clone()),
        tags: vec![
            NODE_KIND_INBOX.to_string(),
            "status:pending".to_string(),
            ATTENTION_DECISION_TAG.to_string(),
        ],
        owner: actor.to_string(),
        body: Value::Object(inbox_map),
    });
    ops.push(CommitOp::PutEdge {
        actor: actor.to_string(),
        src: plan.inbox_id.clone(),
        dst: Handle::Node(plan.draft_id.clone()),
        kind: Some(EDGE_KIND_INBOX_FOR.to_string()),
    });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DRAFT_STAGED.to_string(),
        actor: actor.to_string(),
        target: format!("node:{}", plan.draft_id),
        payload: json!({
            "draft_id": plan.draft_id,
            "inbox_id": plan.inbox_id,
            "command_id": plan.command_id,
            "run_id": run_id,
            "scope_id": plan.draft.scope_id,
            "target_tool": plan.draft.target_tool,
            "payload_sha256": plan.draft.payload_sha256,
            "params_sha256": plan.params_sha256,
            "approver_principal": plan.draft.approver_principal,
            "hwm_trust_class": plan.draft.hwm_trust_class,
        }),
    });
    Ok(())
}

fn append_quiet_watermark_op(
    store: &dyn StoreBackend,
    scope_id: &str,
    stream_key: &str,
    last_seq: u64,
    actor: &str,
    now_ms: i64,
    out: (&mut Vec<Precondition>, &mut Vec<CommitOp>),
) -> Result<(), CosError> {
    let (pre, ops) = out;
    let pk = derive_watermark_pk(scope_id, stream_key);
    let mut wm = match table_get(store, TABLE_COS_WATERMARKS, &pk)? {
        Some(row) => CosWatermark::from_row(&row)?,
        None => CosWatermark::fresh(pk.clone(), scope_id, stream_key),
    };
    pre.push(table_version_pre(TABLE_COS_WATERMARKS, &pk, wm.version));
    wm.last_seq = wm.last_seq.max(last_seq);
    wm.last_event_ms = wm.last_event_ms.max(now_ms);
    wm.updated_at_ms = now_ms;
    ops.push(wm.to_put_op(actor)?);
    Ok(())
}

fn resolve_loop_def_id(provider_pkg: &str, loop_id: &str) -> String {
    if loop_id.starts_with(ID_PREFIX_LOOP_DEF) {
        return loop_id.to_string();
    }
    if let Some((pkg, id)) = loop_id.split_once('.') {
        return format!("{ID_PREFIX_LOOP_DEF}{pkg}:{id}");
    }
    format!("{ID_PREFIX_LOOP_DEF}{provider_pkg}:{loop_id}")
}

fn build_agent_spawn_action(
    scope_id: &str,
    run_id: &str,
    step: &AgentStep,
    allowed_tools: &[String],
    tool_policy: &CosAgentToolPolicy,
    child_budget: Option<&ScopeBudget>,
) -> Action {
    Action::Spawn {
        scope_id: scope_id.to_string(),
        spec: json!({
            "run_id": run_id,
            "step_id": step.id,
            "acting_mode": ActingMode::AgentSelf,
            "context_mode": step.context_mode,
            "max_door": DoorClass::Read.as_str(),
            "allowed_tools": allowed_tools,
            "tool_policy": tool_policy,
            "timeout_ms": step.timeout_ms,
            "budget": child_budget,
        }),
    }
}

/// Durable, lease-fenced CoS loop engine operating over an injected
/// `Arc<dyn StoreBackend>` (zero `impromptu_store` or sibling crate deps).
#[derive(Clone)]
pub struct CosLoopEngine {
    store: Arc<dyn StoreBackend>,
    config: CosPumpConfig,
    ingress: CosIngress,
    approval_verifier: Arc<dyn OneWayApprovalVerifier>,
    pending_actions: Arc<Mutex<Vec<Action>>>,
}

impl CosLoopEngine {
    pub fn new(store: Arc<dyn StoreBackend>, config: CosPumpConfig) -> Result<Self, CosError> {
        config.validate()?;
        let ingress = CosIngress::new(
            Arc::clone(&store),
            config.actor.clone(),
            CosIngressConfig::default(),
        )?;
        Ok(Self {
            store,
            config,
            ingress,
            approval_verifier: Arc::new(BackendOneWayApprovalVerifier),
            pending_actions: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn with_approval_verifier(mut self, verifier: Arc<dyn OneWayApprovalVerifier>) -> Self {
        self.approval_verifier = verifier;
        self
    }

    pub fn store(&self) -> &Arc<dyn StoreBackend> {
        &self.store
    }

    pub fn config(&self) -> &CosPumpConfig {
        &self.config
    }

    pub fn ingress(&self) -> &CosIngress {
        &self.ingress
    }

    /// Idempotently ensures all six versioned `cos_*` tables exist.
    pub fn ensure_tables(&self) -> Result<(), CosError> {
        ensure_cos_tables(self.store.as_ref())
    }

    fn push_actions(&self, actions: &[Action]) {
        if actions.is_empty() {
            return;
        }
        let mut guard = lock_or_recover(&self.pending_actions);
        guard.extend(actions.iter().cloned());
    }

    /// Drains queued [`Action`]s produced by the pump for [`CosProtocol::on`].
    pub fn drain_actions(&self) -> Vec<Action> {
        let mut guard = lock_or_recover(&self.pending_actions);
        std::mem::take(&mut *guard)
    }

    /// Claims or renews `lease:cos:pump:<store_uid>` (`0` writes while fresh).
    pub fn claim_or_renew_pump_lease(&self) -> Result<Option<ClaimedLease>, CosError> {
        let lease_id = pump_lease_id(&self.config.store_uid)?;
        let now_ms = self.store.now_ms();
        match plan_lease_claim(
            self.store.as_ref(),
            &lease_id,
            &self.config.actor,
            &self.config.boot_id,
            self.config.pump_lease_ttl_ms,
            now_ms,
            true,
        )? {
            LeasePlan::AlreadyFresh(lease) => Ok(Some(lease)),
            LeasePlan::HeldByOther => Ok(None),
            LeasePlan::Write { pre, op, .. } => {
                match self.store.commit_with_meta(
                    &self.config.actor,
                    &[pre],
                    &[op],
                    &request_meta(),
                ) {
                    Ok(res) => {
                        let node = find_committed_node(self.store.as_ref(), &res, &lease_id)?;
                        Ok(Some(ClaimedLease::from_node(&node)?))
                    }
                    Err(CommitError::PreconditionFailed(_)) => Ok(None),
                    Err(err) => Err(map_commit_err(&lease_id, err)),
                }
            }
        }
    }

    /// Releases a held `lease:cos:*` in place (`holder_boot_id = ""`, `expires_at_ms = 0`).
    pub fn release_lease(&self, lease: &ClaimedLease) -> Result<(), CosError> {
        self.store
            .commit_with_meta(
                &self.config.actor,
                &[lease.precondition()],
                &[lease.release_op(&self.config.actor)],
                &request_meta(),
            )
            .map(|_| ())
            .map_err(|err| map_commit_err(&lease.lease_id, err))
    }

    /// Records a pure zero-delta probe tick updating `cos_watermarks` (and an
    /// optional `cos_timers` row) strictly with `silent: true` (`0`
    /// `StoreEvent`s, `0` `knowledge` nodes), pinned on `policy:scope:<id>:cos`.
    pub fn record_quiet_tick(
        &self,
        scope_id: &str,
        stream_key: &str,
        last_seq: u64,
        rearm_timer: Option<&CosTimerSpec>,
    ) -> Result<(), CosError> {
        validate_key(stream_key, "stream_key")?;
        let policy = read_cos_scope_policy(self.store.as_ref(), scope_id)?;
        if policy.policy.paused {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                &policy.node_id,
                format!("scope '{scope_id}' is paused"),
            ));
        }
        let now_ms = self.store.now_ms();
        let mut pre = vec![policy.precondition()];
        let mut ops = Vec::new();
        append_quiet_watermark_op(
            self.store.as_ref(),
            scope_id,
            stream_key,
            last_seq,
            &self.config.actor,
            now_ms,
            (&mut pre, &mut ops),
        )?;
        if let Some(spec) = rearm_timer {
            append_arm_timer_op(
                self.store.as_ref(),
                spec,
                &self.config.actor,
                now_ms,
                &mut pre,
                &mut ops,
            )?;
        }
        self.store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
            .map(|_| ())
            .map_err(|err| map_commit_err(stream_key, err))
    }

    /// Starts a new `cos.loop_run` for an enabled `cos.loop_binding` (or
    /// returns `(run_id, false)` if a non-terminal run already exists).
    pub fn start_run(&self, req: &StartRunRequest) -> Result<(String, bool), CosError> {
        let policy = read_cos_scope_policy(self.store.as_ref(), &req.scope_id)?;
        if policy.policy.paused {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                &policy.node_id,
                format!("scope '{}' is paused", req.scope_id),
            ));
        }
        let loop_def = load_loop_def(self.store.as_ref(), &req.loop_def_id)?;
        let binding = verify_binding_active(
            self.store.as_ref(),
            &req.binding_id,
            &req.scope_id,
            &loop_def,
        )?;
        let subject_key = match loop_def.def.cardinality {
            LoopCardinality::SingletonPerScope => None,
            LoopCardinality::PerSubjectKey => {
                let sk = req.subject_key.as_deref().ok_or_else(|| {
                    CosError::at(
                        CosErrorCode::InvalidField,
                        "subject_key",
                        "per_subject_key loop requires subject_key",
                    )
                })?;
                validate_key(sk, "subject_key")?;
                Some(sk)
            }
        };
        let run_id = loop_run_id(
            &req.scope_id,
            &loop_def.provider_pkg,
            &loop_def.def.id,
            subject_key,
        )?;
        if let Some(existing) = read_live_node(self.store.as_ref(), &run_id)? {
            let status = decode_run_status(&existing)?;
            if !status.is_terminal() {
                return Ok((run_id, false));
            }
            return Err(CosError::at(
                CosErrorCode::InvalidState,
                &run_id,
                format!("cos.loop_run '{run_id}' is already done"),
            ));
        }

        let max_active = policy
            .policy
            .effective_max_active_runs(loop_def.def.effective_max_active_runs_per_scope());
        let active_count = read_nodes_by_tag(self.store.as_ref(), NODE_KIND_LOOP_RUN)?
            .into_iter()
            .filter(|n| {
                n.body.get("scope_id").and_then(Value::as_str) == Some(req.scope_id.as_str())
                    && n.body.get("loop_def_id").and_then(Value::as_str)
                        == Some(req.loop_def_id.as_str())
                    && decode_run_status(n).is_ok_and(LoopRunStatus::counts_as_active)
            })
            .count();
        if active_count >= max_active as usize {
            return Err(CosError::at(
                CosErrorCode::CapacityExceeded,
                &req.loop_def_id,
                format!(
                    "active runs ({active_count}) reached cap {max_active} in scope '{}'",
                    req.scope_id
                ),
            ));
        }

        let now_ms = self.store.now_ms();
        let budget = loop_def.def.budget.to_scope_budget(now_ms)?;
        let approved_sha256 = binding
            .body
            .get("approved_sha256")
            .and_then(Value::as_str)
            .unwrap_or(&loop_def.provider_sha256)
            .to_string();
        let run = CosLoopRun {
            acting_mode: ActingMode::AgentSelf,
            approved_sha256,
            binding_id: req.binding_id.clone(),
            budget,
            consecutive_errors: 0,
            current_step: loop_def.def.entry.clone(),
            epoch: 1,
            hwm_trust_class: req.initial_trust_class,
            iteration: 1,
            last_error: None,
            last_fencing_token: 0,
            loop_def_id: loop_def.node_id.clone(),
            next_due_at_ms: None,
            outcome: None,
            pause_reason: None,
            pending_draft_id: None,
            quiet_streak: 0,
            scope_id: req.scope_id.clone(),
            snoozed_until_ms: None,
            started_at_ms: now_ms,
            step_seq: 0,
            steps_in_iter: 0,
            subject_key: subject_key.map(str::to_string),
            summary: None,
            updated_at_ms: now_ms,
        };
        let runtime = RunRuntimeState {
            causation: req.causation.clone(),
            ..RunRuntimeState::default()
        };
        let ledger = CosBudgetLedgerRow::fresh(
            &run_id,
            &req.scope_id,
            &loop_def.provider_pkg,
            now_ms,
            runtime.to_value()?,
        );
        let body = serde_json::to_value(&run)
            .map_err(|err| CosError::at(CosErrorCode::ParseError, &run_id, err.to_string()))?;
        let pre = vec![
            Precondition::NodeVersion {
                id: run_id.clone(),
                expected: 0,
            },
            policy.precondition(),
            table_version_pre(TABLE_COS_BUDGET_LEDGER, &run_id, 0),
        ];
        let ops = vec![
            CommitOp::PutNode {
                id: Some(run_id.clone()),
                tags: vec![
                    NODE_KIND_LOOP_RUN.to_string(),
                    format!("{TAG_PREFIX_COS_SCOPE}{}", req.scope_id),
                    format!("{TAG_PREFIX_COS_PKG}{}", loop_def.provider_pkg),
                    LoopRunStatus::Ready.tag(),
                ],
                owner: self.config.actor.clone(),
                body,
            },
            CommitOp::PutEdge {
                actor: self.config.actor.clone(),
                src: run_id.clone(),
                dst: Handle::Node(req.binding_id.clone()),
                kind: Some(EDGE_KIND_INSTANCE_OF.to_string()),
            },
            ledger.to_put_op(&self.config.actor)?,
        ];
        match self
            .store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
        {
            Ok(_) => Ok((run_id, true)),
            Err(CommitError::PreconditionFailed(msg)) => {
                if let Some(existing) = read_live_node(self.store.as_ref(), &run_id)? {
                    if !decode_run_status(&existing)?.is_terminal() {
                        return Ok((run_id, false));
                    }
                }
                Err(CosError::at(CosErrorCode::CasConflict, &run_id, msg))
            }
            Err(err) => Err(map_commit_err(&run_id, err)),
        }
    }

    fn find_enabled_binding(
        &self,
        scope_id: &str,
        loop_def: &LoadedLoopDef,
    ) -> Result<Option<Node>, CosError> {
        let bindings = read_nodes_by_tag(self.store.as_ref(), NODE_KIND_LOOP_BINDING)?;
        for b in bindings {
            if b.body.get("scope_id").and_then(Value::as_str) == Some(scope_id)
                && b.body.get("loop_def_id").and_then(Value::as_str)
                    == Some(loop_def.node_id.as_str())
                && verify_binding_active(self.store.as_ref(), &b.id, scope_id, loop_def).is_ok()
            {
                return Ok(Some(b));
            }
        }
        Ok(None)
    }

    /// Routes one [`CoalescedWake`] to either start a new `cos.loop_run` or
    /// advance a matching `waiting_event` (or resuming `scope_paused`
    /// `waiting_event`) run with single-catchup timer cancellation.
    pub fn deliver_wake(&self, wake: &CoalescedWake) -> Result<WakeDeliveryOutcome, CosError> {
        let policy = read_cos_scope_policy(self.store.as_ref(), &wake.scope_id)?;
        if policy.policy.paused {
            return Ok(WakeDeliveryOutcome::DeferredScopePaused);
        }
        let loop_def_id = resolve_loop_def_id(&wake.provider_pkg, &wake.loop_id);
        let Some(def_node) = read_live_node(self.store.as_ref(), &loop_def_id)? else {
            return Ok(WakeDeliveryOutcome::IgnoredNoBinding);
        };
        let loop_def = crate::catalog::decode_loop_def_node(&def_node)?;
        let Some(binding) = self.find_enabled_binding(&wake.scope_id, &loop_def)? else {
            return Ok(WakeDeliveryOutcome::IgnoredNoBinding);
        };
        let sk = match loop_def.def.cardinality {
            LoopCardinality::SingletonPerScope => None,
            LoopCardinality::PerSubjectKey => wake.subject_key.as_deref(),
        };
        let run_id = loop_run_id(
            &wake.scope_id,
            &loop_def.provider_pkg,
            &loop_def.def.id,
            sk,
        )?;
        if read_live_node(self.store.as_ref(), &run_id)?.is_none() {
            let (id, created) = self.start_run(&StartRunRequest {
                scope_id: wake.scope_id.clone(),
                binding_id: binding.id,
                loop_def_id,
                subject_key: sk.map(str::to_string),
                initial_trust_class: wake.ifc_label.trust_class,
                causation: Some(CausationMeta::from_root(wake.max_store_seq)),
            })?;
            return Ok(if created {
                WakeDeliveryOutcome::Started { run_id: id }
            } else {
                WakeDeliveryOutcome::AlreadyActive { run_id: id }
            });
        }

        let mut loaded = load_run(self.store.as_ref(), &run_id)?;
        let now_ms = self.store.now_ms();
        let resuming_wait = loaded.status == LoopRunStatus::Paused
            && loaded.run.pause_reason.as_deref() == Some(PAUSE_REASON_SCOPE_PAUSED)
            && loaded.runtime.pre_pause_status == Some(LoopRunStatus::WaitingEvent);
        if loaded.status != LoopRunStatus::WaitingEvent && !resuming_wait {
            return Ok(WakeDeliveryOutcome::AlreadyActive { run_id });
        }
        if resuming_wait
            && is_inactive_past_limit(
                loaded.ledger.last_activity_ms,
                loop_def.def.inactivity_pause_days,
                now_ms,
            )
        {
            self.mark_inactivity_paused(&loaded, now_ms)?;
            return Ok(WakeDeliveryOutcome::PausedInactivity { run_id });
        }
        let Some(pending_wait) = loaded.runtime.pending_wait.clone() else {
            return Ok(WakeDeliveryOutcome::IgnoredUnmatched { run_id });
        };
        let matched = wake.items.iter().any(|item| {
            pending_wait.matcher.matches_event(
                &item.trigger_id,
                &item.event_kind,
                wake.subject_key.as_deref(),
            )
        });
        if !matched {
            return Ok(WakeDeliveryOutcome::IgnoredUnmatched { run_id });
        }

        loaded.run.hwm_trust_class = loaded.run.hwm_trust_class.join(wake.ifc_label.trust_class);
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
            max_consecutive_errors: self.config.max_consecutive_errors,
        };
        let mut decision = evaluate_edge_step(
            &tctx,
            &loaded.run.current_step,
            &pending_wait.on_event,
            0,
            true,
            false,
            false,
        )
        .map_err(|rej| CosError::at(CosErrorCode::PolicyViolation, &run_id, rej.reason))?;
        decision.next_ledger.state_json = decision.next_runtime.to_value()?;

        let mut pre = vec![
            Precondition::NodeVersion {
                id: run_id.clone(),
                expected: loaded.node.version,
            },
            policy.precondition(),
            table_version_pre(TABLE_COS_BUDGET_LEDGER, &run_id, loaded.ledger.version),
        ];
        let mut ops = Vec::new();
        let _ = append_timer_status_ops(
            self.store.as_ref(),
            &run_id,
            TimerStatus::Cancelled,
            "event_matched_catchup",
            &self.config.actor,
            now_ms,
            (&mut pre, &mut ops),
        )?;
        if let Some(ref spec) = decision.arm_timer {
            append_arm_timer_op(
                self.store.as_ref(),
                spec,
                &self.config.actor,
                now_ms,
                &mut pre,
                &mut ops,
            )?;
        }
        ops.push(CommitOp::PatchNode {
            id: run_id.clone(),
            patch: decision.next_run.to_mutable_patch()?,
            actor: self.config.actor.clone(),
        });
        append_status_tag_ops(
            &loaded.node,
            decision.next_status.as_str(),
            &self.config.actor,
            &mut ops,
        );
        ops.push(decision.next_ledger.to_put_op(&self.config.actor)?);
        if decision.emit_transition_event {
            ops.push(self.transition_event_op(&run_id, &decision));
        }
        let meta = CommitMeta {
            provenance: Some(CommitProvenance::Request),
            client_op_id: Some(wake.client_op_id.clone()),
            ..CommitMeta::default()
        };
        self.store
            .commit_with_meta(&self.config.actor, &pre, &ops, &meta)
            .map_err(|err| map_commit_err(&run_id, err))?;
        self.push_actions(&decision.actions);
        Ok(WakeDeliveryOutcome::Advanced {
            run_id,
            status: decision.next_status,
        })
    }

    fn mark_inactivity_paused(&self, loaded: &LoadedRun, now_ms: i64) -> Result<(), CosError> {
        let mut next = loaded.run.clone();
        next.pause_reason = Some(PAUSE_REASON_INACTIVITY.to_string());
        next.updated_at_ms = now_ms;
        let pre = vec![Precondition::NodeVersion {
            id: loaded.node.id.clone(),
            expected: loaded.node.version,
        }];
        let mut ops = vec![CommitOp::PatchNode {
            id: loaded.node.id.clone(),
            patch: next.to_mutable_patch()?,
            actor: self.config.actor.clone(),
        }];
        append_status_tag_ops(
            &loaded.node,
            LoopRunStatus::Paused.as_str(),
            &self.config.actor,
            &mut ops,
        );
        self.store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
            .map(|_| ())
            .map_err(|err| map_commit_err(&loaded.node.id, err))
    }

    /// Reconciles `policy:scope:<scope_id>:cos` pause/resume against all runs
    /// in `scope_id`.
    pub fn sync_scope_policy(&self, scope_id: &str) -> Result<ScopeSyncReport, CosError> {
        let policy = read_cos_scope_policy(self.store.as_ref(), scope_id)?;
        let now_ms = self.store.now_ms();
        let mut report = ScopeSyncReport::default();
        let nodes = read_nodes_by_tag(self.store.as_ref(), NODE_KIND_LOOP_RUN)?;
        for node in nodes {
            if node.body.get("scope_id").and_then(Value::as_str) != Some(scope_id) {
                continue;
            }
            let mut loaded = load_run(self.store.as_ref(), &node.id)?;
            if policy.policy.paused {
                if loaded.status == LoopRunStatus::Running {
                    // In-flight runner's CAS against `policy:scope:<id>:cos`
                    // will fail and park cleanly; still emit Cancel.
                    report.actions.push(Action::Cancel {
                        target: loaded.node.id.clone(),
                        reason: PAUSE_REASON_SCOPE_PAUSED.to_string(),
                    });
                    continue;
                }
                if !loaded.status.is_pausable_by_scope() {
                    continue;
                }
                loaded.runtime.pre_pause_status = Some(loaded.status);
                loaded.run.epoch = loaded.run.epoch.saturating_add(1);
                loaded.run.pause_reason = Some(PAUSE_REASON_SCOPE_PAUSED.to_string());
                loaded.run.updated_at_ms = now_ms;
                loaded.ledger.state_json = loaded.runtime.to_value()?;
                loaded.ledger.updated_at_ms = now_ms;
                let mut pre = vec![
                    Precondition::NodeVersion {
                        id: loaded.node.id.clone(),
                        expected: loaded.node.version,
                    },
                    policy.precondition(),
                    table_version_pre(
                        TABLE_COS_BUDGET_LEDGER,
                        &loaded.node.id,
                        loaded.ledger.version,
                    ),
                ];
                let mut ops = Vec::new();
                let _ = append_timer_status_ops(
                    self.store.as_ref(),
                    &loaded.node.id,
                    TimerStatus::Paused,
                    PAUSE_REASON_SCOPE_PAUSED,
                    &self.config.actor,
                    now_ms,
                    (&mut pre, &mut ops),
                )?;
                ops.push(CommitOp::PatchNode {
                    id: loaded.node.id.clone(),
                    patch: loaded.run.to_mutable_patch()?,
                    actor: self.config.actor.clone(),
                });
                append_status_tag_ops(
                    &loaded.node,
                    LoopRunStatus::Paused.as_str(),
                    &self.config.actor,
                    &mut ops,
                );
                ops.push(loaded.ledger.to_put_op(&self.config.actor)?);
                self.store
                    .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
                    .map_err(|err| map_commit_err(&loaded.node.id, err))?;
                report.actions.push(Action::Cancel {
                    target: loaded.node.id.clone(),
                    reason: PAUSE_REASON_SCOPE_PAUSED.to_string(),
                });
                report.paused_runs.push(loaded.node.id);
            } else if loaded.status == LoopRunStatus::Paused
                && loaded.run.pause_reason.as_deref() == Some(PAUSE_REASON_SCOPE_PAUSED)
            {
                let loop_def = load_loop_def(self.store.as_ref(), &loaded.run.loop_def_id)?;
                if is_inactive_past_limit(
                    loaded.ledger.last_activity_ms,
                    loop_def.def.inactivity_pause_days,
                    now_ms,
                ) {
                    self.mark_inactivity_paused(&loaded, now_ms)?;
                    report.inactivity_paused_runs.push(loaded.node.id);
                    continue;
                }
                let target = loaded
                    .runtime
                    .pre_pause_status
                    .take()
                    .unwrap_or(LoopRunStatus::Ready);
                loaded.run.pause_reason = None;
                loaded.run.updated_at_ms = now_ms;
                loaded.ledger.state_json = loaded.runtime.to_value()?;
                loaded.ledger.updated_at_ms = now_ms;
                let mut pre = vec![
                    Precondition::NodeVersion {
                        id: loaded.node.id.clone(),
                        expected: loaded.node.version,
                    },
                    policy.precondition(),
                    table_version_pre(
                        TABLE_COS_BUDGET_LEDGER,
                        &loaded.node.id,
                        loaded.ledger.version,
                    ),
                ];
                let mut ops = Vec::new();
                let _ = append_resume_run_timers_ops(
                    self.store.as_ref(),
                    &loaded.node.id,
                    loaded.run.epoch,
                    &self.config.actor,
                    now_ms,
                    &mut pre,
                    &mut ops,
                )?;
                ops.push(CommitOp::PatchNode {
                    id: loaded.node.id.clone(),
                    patch: loaded.run.to_mutable_patch()?,
                    actor: self.config.actor.clone(),
                });
                append_status_tag_ops(
                    &loaded.node,
                    target.as_str(),
                    &self.config.actor,
                    &mut ops,
                );
                ops.push(loaded.ledger.to_put_op(&self.config.actor)?);
                self.store
                    .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
                    .map_err(|err| map_commit_err(&loaded.node.id, err))?;
                report.resumed_runs.push(loaded.node.id);
            }
        }
        self.push_actions(&report.actions);
        Ok(report)
    }

    fn fire_one_timer(&self, mut timer: CosTimer, now_ms: i64) -> Result<bool, CosError> {
        let policy = read_cos_scope_policy(self.store.as_ref(), &timer.scope_id)?;
        if policy.policy.paused {
            return Ok(false);
        }
        let Some(run_node) = read_live_node(self.store.as_ref(), &timer.run_id)? else {
            return self.cancel_stale_timer(timer, "run_missing", now_ms).map(|()| false);
        };
        let _ = run_node;
        let loaded = load_run(self.store.as_ref(), &timer.run_id)?;
        if loaded.run.epoch != timer.epoch || loaded.run.step_seq != timer.step_seq {
            return self.cancel_stale_timer(timer, "stale_cursor", now_ms).map(|()| false);
        }
        match timer.kind {
            TimerKind::GotoDelay if loaded.status == LoopRunStatus::Sleeping => {
                let mut next_run = loaded.run.clone();
                next_run.next_due_at_ms = None;
                next_run.updated_at_ms = now_ms;
                let pre = vec![
                    table_version_pre(TABLE_COS_TIMERS, &timer.timer_id, timer.version),
                    Precondition::NodeVersion {
                        id: loaded.node.id.clone(),
                        expected: loaded.node.version,
                    },
                    policy.precondition(),
                ];
                timer.status = TimerStatus::Fired;
                timer.updated_at_ms = now_ms;
                let mut ops = vec![
                    timer.to_put_op(&self.config.actor)?,
                    CommitOp::PatchNode {
                        id: loaded.node.id.clone(),
                        patch: next_run.to_mutable_patch()?,
                        actor: self.config.actor.clone(),
                    },
                ];
                append_status_tag_ops(
                    &loaded.node,
                    LoopRunStatus::Ready.as_str(),
                    &self.config.actor,
                    &mut ops,
                );
                match self
                    .store
                    .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
                {
                    Ok(_) => Ok(true),
                    Err(CommitError::PreconditionFailed(_)) => Ok(false),
                    Err(err) => Err(map_commit_err(&timer.timer_id, err)),
                }
            }
            TimerKind::WaitTimeout if loaded.status == LoopRunStatus::WaitingEvent => {
                let Some(pw) = loaded.runtime.pending_wait.clone() else {
                    return self.cancel_stale_timer(timer, "missing_wait", now_ms).map(|()| false);
                };
                let loop_def = load_loop_def(self.store.as_ref(), &loaded.run.loop_def_id)?;
                let tctx = TransitionContext {
                    run_id: &loaded.node.id,
                    provider_pkg: &loop_def.provider_pkg,
                    loop_def: &loop_def.def,
                    graph: &loop_def.graph,
                    policy: &policy.policy,
                    run: &loaded.run,
                    ledger: &loaded.ledger,
                    runtime: &loaded.runtime,
                    child_split: None,
                    now_ms,
                    max_consecutive_errors: self.config.max_consecutive_errors,
                };
                let mut decision = evaluate_edge_step(
                    &tctx,
                    &loaded.run.current_step,
                    &pw.on_timeout,
                    0,
                    false,
                    false,
                    false,
                )
                .map_err(|rej| {
                    CosError::at(CosErrorCode::PolicyViolation, &loaded.node.id, rej.reason)
                })?;
                decision.next_ledger.state_json = decision.next_runtime.to_value()?;
                let mut pre = vec![
                    table_version_pre(TABLE_COS_TIMERS, &timer.timer_id, timer.version),
                    Precondition::NodeVersion {
                        id: loaded.node.id.clone(),
                        expected: loaded.node.version,
                    },
                    policy.precondition(),
                    table_version_pre(
                        TABLE_COS_BUDGET_LEDGER,
                        &loaded.node.id,
                        loaded.ledger.version,
                    ),
                ];
                timer.status = TimerStatus::Fired;
                timer.updated_at_ms = now_ms;
                let mut ops = vec![timer.to_put_op(&self.config.actor)?];
                if let Some(ref spec) = decision.arm_timer {
                    append_arm_timer_op(
                        self.store.as_ref(),
                        spec,
                        &self.config.actor,
                        now_ms,
                        &mut pre,
                        &mut ops,
                    )?;
                }
                ops.push(CommitOp::PatchNode {
                    id: loaded.node.id.clone(),
                    patch: decision.next_run.to_mutable_patch()?,
                    actor: self.config.actor.clone(),
                });
                append_status_tag_ops(
                    &loaded.node,
                    decision.next_status.as_str(),
                    &self.config.actor,
                    &mut ops,
                );
                ops.push(decision.next_ledger.to_put_op(&self.config.actor)?);
                if decision.emit_transition_event {
                    ops.push(self.transition_event_op(&loaded.node.id, &decision));
                }
                match self
                    .store
                    .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
                {
                    Ok(_) => {
                        self.push_actions(&decision.actions);
                        Ok(true)
                    }
                    Err(CommitError::PreconditionFailed(_)) => Ok(false),
                    Err(err) => Err(map_commit_err(&timer.timer_id, err)),
                }
            }
            TimerKind::CoalesceFlush | TimerKind::CommitmentSla => Ok(false),
            _ => self.cancel_stale_timer(timer, "status_mismatch", now_ms).map(|()| false),
        }
    }

    fn cancel_stale_timer(
        &self,
        mut timer: CosTimer,
        reason: &str,
        now_ms: i64,
    ) -> Result<(), CosError> {
        let pre = vec![table_version_pre(
            TABLE_COS_TIMERS,
            &timer.timer_id,
            timer.version,
        )];
        timer.status = TimerStatus::Cancelled;
        timer.pause_reason = Some(reason.to_string());
        timer.updated_at_ms = now_ms;
        match self.store.commit_with_meta(
            &self.config.actor,
            &pre,
            &[timer.to_put_op(&self.config.actor)?],
            &request_meta(),
        ) {
            Ok(_) | Err(CommitError::PreconditionFailed(_)) => Ok(()),
            Err(err) => Err(map_commit_err(&timer.timer_id, err)),
        }
    }

    /// Atomically claims (or steals after expiry) `lease:cos:run:<run_id>` and
    /// transitions `cos.loop_run` to `status:running`, pinned on
    /// `policy:scope:<scope_id>:cos` (and optional `pump_lease`).
    pub fn claim_step(&self, run_id: &str) -> Result<Option<ClaimedStep>, CosError> {
        self.claim_step_with_pump_lease(run_id, None)
    }

    /// Same as [`Self::claim_step`], additionally fencing on a held `lease:cos:pump:*`.
    pub fn claim_step_with_pump_lease(
        &self,
        run_id: &str,
        pump_lease: Option<&ClaimedLease>,
    ) -> Result<Option<ClaimedStep>, CosError> {
        if is_maintenance_draining(self.store.as_ref()) {
            return Ok(None);
        }
        let loaded = load_run(self.store.as_ref(), run_id)?;
        if !matches!(loaded.status, LoopRunStatus::Ready | LoopRunStatus::Running) {
            return Ok(None);
        }
        let policy = read_cos_scope_policy(self.store.as_ref(), &loaded.run.scope_id)?;
        if policy.policy.paused {
            return Ok(None);
        }
        let loop_def = load_loop_def(self.store.as_ref(), &loaded.run.loop_def_id)?;
        let _ = verify_binding_active(
            self.store.as_ref(),
            &loaded.run.binding_id,
            &loaded.run.scope_id,
            &loop_def,
        )?;
        let step = loop_def
            .def
            .steps
            .iter()
            .find(|s| s.id() == loaded.run.current_step)
            .cloned()
            .ok_or_else(|| {
                CosError::at(
                    CosErrorCode::DanglingRef,
                    run_id,
                    format!("step '{}' missing from loop_def", loaded.run.current_step),
                )
            })?;

        let now_ms = self.store.now_ms();
        let mut allowed_agent_tools = Vec::new();
        let mut child_split = None;
        let mut preflight_budget_error = None;
        if now_ms > loaded.run.budget.deadline_ms {
            preflight_budget_error = Some(format!(
                "budget_exhausted: deadline_ms {} exceeded at {now_ms}",
                loaded.run.budget.deadline_ms
            ));
        } else if let LoopStep::Agent(ref agent_step) = step {
            allowed_agent_tools = validate_agent_step_tools(agent_step, &self.config.tool_policy)?;
            let req = ChildBudgetRequest::clamped_for(
                &loaded.run.budget,
                self.config.agent_child_max_tokens,
                agent_step.timeout_ms,
                now_ms,
            );
            match reserve_agent_child_budget(&loaded.run.budget, &req) {
                Ok(split) => child_split = Some(split),
                Err(err) => preflight_budget_error = Some(format!("budget_exhausted: {}", err.message)),
            }
        } else if let Err(msg) = loaded.run.budget.try_debit(0, 0, 1, 0) {
            preflight_budget_error = Some(format!("budget_exhausted: {msg}"));
        }

        let lease_id = run_lease_id(run_id)?;
        let (lease_pre, lease_op, fencing_token) = match plan_lease_claim(
            self.store.as_ref(),
            &lease_id,
            &self.config.actor,
            &self.config.boot_id,
            self.config.run_lease_ttl_ms,
            now_ms,
            false,
        )? {
            LeasePlan::Write {
                pre,
                op,
                fencing_token,
            } => (pre, op, fencing_token),
            LeasePlan::AlreadyFresh(_) | LeasePlan::HeldByOther => return Ok(None),
        };

        let mut next_run = loaded.run.clone();
        next_run.last_fencing_token = next_run.last_fencing_token.max(fencing_token);
        next_run.updated_at_ms = now_ms;
        let mut pre = vec![
            lease_pre,
            Precondition::NodeVersion {
                id: run_id.to_string(),
                expected: loaded.node.version,
            },
            policy.precondition(),
        ];
        if let Some(pl) = pump_lease {
            pre.push(pl.precondition());
        }
        let mut ops = vec![
            lease_op,
            CommitOp::PatchNode {
                id: run_id.to_string(),
                patch: next_run.to_mutable_patch()?,
                actor: self.config.actor.clone(),
            },
        ];
        append_status_tag_ops(
            &loaded.node,
            LoopRunStatus::Running.as_str(),
            &self.config.actor,
            &mut ops,
        );

        let res = match self
            .store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
        {
            Ok(r) => r,
            Err(CommitError::PreconditionFailed(_)) => return Ok(None),
            Err(err) => return Err(map_commit_err(run_id, err)),
        };
        let lease_node = find_committed_node(self.store.as_ref(), &res, &lease_id)?;
        let run_node = find_committed_node(self.store.as_ref(), &res, run_id)?;
        let lease = ClaimedLease::from_node(&lease_node)?;
        Ok(Some(ClaimedStep {
            run_id: run_id.to_string(),
            run_node,
            run: next_run,
            ledger: loaded.ledger,
            runtime: loaded.runtime,
            provider_pkg: loop_def.provider_pkg.clone(),
            loop_id: loop_def.def.id.clone(),
            step,
            lease,
            pump_lease: pump_lease.cloned(),
            policy,
            child_split,
            allowed_agent_tools,
            preflight_budget_error,
            loop_def,
        }))
    }

    fn transition_event_op(&self, run_id: &str, decision: &TransitionDecision) -> CommitOp {
        CommitOp::EmitEvent {
            kind: EVENT_LOOP_TRANSITION.to_string(),
            actor: self.config.actor.clone(),
            target: format!("node:{run_id}"),
            payload: json!({
                "run_id": run_id,
                "scope_id": decision.next_run.scope_id,
                "status": decision.next_status.as_str(),
                "step": decision.next_run.current_step,
                "epoch": decision.next_run.epoch,
                "iteration": decision.next_run.iteration,
                "step_seq": decision.next_run.step_seq,
                "outcome": decision.next_run.outcome,
                "reason": decision.reason,
                "hwm_trust_class": decision.next_run.hwm_trust_class,
            }),
        }
    }

    fn lease_still_owned(&self, lease: &ClaimedLease) -> Result<bool, CosError> {
        let Some(node) = read_live_node(self.store.as_ref(), &lease.lease_id)? else {
            return Ok(false);
        };
        if node.version != lease.version || node.has_tag(LEASE_COMPLETED_TAG) {
            return Ok(false);
        }
        let cur = ClaimedLease::from_node(&node)?;
        Ok(cur.holder_principal == lease.holder_principal
            && cur.holder_boot_id == lease.holder_boot_id
            && cur.fencing_token == lease.fencing_token)
    }

    fn park_after_policy_pause(
        &self,
        claim: &ClaimedStep,
        policy_version: u64,
        now_ms: i64,
    ) -> Result<StepCommitOutcome, CosError> {
        let mut next_run = claim.run.clone();
        next_run.epoch = next_run.epoch.saturating_add(1);
        next_run.pause_reason = Some(PAUSE_REASON_SCOPE_PAUSED.to_string());
        next_run.updated_at_ms = now_ms;
        let mut next_rt = claim.runtime.clone();
        next_rt.pre_pause_status = Some(LoopRunStatus::Ready);
        let mut next_ledger = claim.ledger.clone();
        next_ledger.state_json = next_rt.to_value()?;
        next_ledger.updated_at_ms = now_ms;
        let mut pre = vec![
            claim.lease.precondition(),
            Precondition::NodeVersion {
                id: claim.run_id.clone(),
                expected: claim.run_node.version,
            },
            table_version_pre(TABLE_COS_BUDGET_LEDGER, &claim.run_id, claim.ledger.version),
        ];
        if let Some(ref pl) = claim.pump_lease {
            pre.push(pl.precondition());
        }
        let mut ops = Vec::new();
        let _ = append_timer_status_ops(
            self.store.as_ref(),
            &claim.run_id,
            TimerStatus::Paused,
            PAUSE_REASON_SCOPE_PAUSED,
            &self.config.actor,
            now_ms,
            (&mut pre, &mut ops),
        )?;
        ops.push(CommitOp::PatchNode {
            id: claim.run_id.clone(),
            patch: next_run.to_mutable_patch()?,
            actor: self.config.actor.clone(),
        });
        append_status_tag_ops(
            &claim.run_node,
            LoopRunStatus::Paused.as_str(),
            &self.config.actor,
            &mut ops,
        );
        ops.push(next_ledger.to_put_op(&self.config.actor)?);
        ops.push(claim.lease.release_op(&self.config.actor));
        let res = self
            .store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
            .map_err(|err| map_commit_err(&claim.run_id, err))?;
        let run_node = find_committed_node(self.store.as_ref(), &res, &claim.run_id)?;
        let actions = vec![Action::Cancel {
            target: claim.run_id.clone(),
            reason: PAUSE_REASON_SCOPE_PAUSED.to_string(),
        }];
        self.push_actions(&actions);
        Ok(StepCommitOutcome::ParkedScopePaused {
            run_id: claim.run_id.clone(),
            run_version: run_node.version,
            policy_version,
            actions,
        })
    }

    fn is_claim_fenced_out(&self, claim: &ClaimedStep) -> Result<bool, CosError> {
        if !self.lease_still_owned(&claim.lease)? {
            return Ok(true);
        }
        if let Some(ref pl) = claim.pump_lease {
            if !self.lease_still_owned(pl)? {
                return Ok(true);
            }
        }
        let run_cur = read_live_node(self.store.as_ref(), &claim.run_id)?;
        Ok(run_cur.as_ref().map(|n| n.version) != Some(claim.run_node.version))
    }

    fn handle_step_commit_err(
        &self,
        claim: &ClaimedStep,
        err: CommitError,
        now_ms: i64,
    ) -> Result<StepCommitOutcome, CosError> {
        match err {
            CommitError::PreconditionFailed(msg) => {
                self.handle_step_cas_conflict(claim, msg, now_ms)
            }
            // DeclarativePolicyEngine / LeaseValidator evaluate monotonic
            // counters (e.g. `last_fencing_token`, `epoch`, `step_seq`) before
            // the backend checks `Precondition::NodeVersion`, so a stale
            // zombie commit whose lease/run version already moved is a CAS
            // conflict rather than a generic Store error.
            CommitError::Validation(msg) if self.is_claim_fenced_out(claim)? => Err(CosError::at(
                CosErrorCode::CasConflict,
                &claim.run_id,
                format!("stale fenced claim rejected: {msg}"),
            )),
            other => Err(map_commit_err(&claim.run_id, other)),
        }
    }

    fn handle_step_cas_conflict(
        &self,
        claim: &ClaimedStep,
        msg: String,
        now_ms: i64,
    ) -> Result<StepCommitOutcome, CosError> {
        if self.is_claim_fenced_out(claim)? {
            return Err(CosError::at(CosErrorCode::CasConflict, &claim.run_id, msg));
        }
        match read_cos_scope_policy(self.store.as_ref(), &claim.run.scope_id) {
            Ok(snap) if snap.policy.paused => {
                self.park_after_policy_pause(claim, snap.version, now_ms)
            }
            Err(_) => {
                let ver = read_live_node(self.store.as_ref(), &claim.policy.node_id)
                    .ok()
                    .flatten()
                    .map_or(0, |n| n.version);
                self.park_after_policy_pause(claim, ver, now_ms)
            }
            Ok(_) => Err(CosError::at(CosErrorCode::CasConflict, &claim.run_id, msg)),
        }
    }

    /// Commits a claimed step's [`StepOutput`] under coordinator `Request`
    /// provenance (preserving `hwm_trust_class` monotonically).
    pub fn complete_step(
        &self,
        claim: &ClaimedStep,
        output: &StepOutput,
    ) -> Result<StepCommitOutcome, CosError> {
        self.complete_step_with_provenance(claim, output, CommitProvenance::Request)
    }

    /// Commits a claimed step's [`StepOutput`] with explicit caller provenance.
    /// Rejects `CommitProvenance::UntrustedData` fail-closed (never laundering
    /// direct tainted commits into `cos.draft` or `lease:cos:*`).
    pub fn complete_step_with_provenance(
        &self,
        claim: &ClaimedStep,
        output: &StepOutput,
        provenance: CommitProvenance,
    ) -> Result<StepCommitOutcome, CosError> {
        if provenance == CommitProvenance::UntrustedData {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                &claim.run_id,
                "untrusted_data provenance cannot commit cos.draft or loop transitions directly",
            ));
        }
        self.complete_step_inner(claim, output, provenance, Vec::new(), Vec::new(), false)
    }

    fn complete_step_inner(
        &self,
        claim: &ClaimedStep,
        output: &StepOutput,
        provenance: CommitProvenance,
        extra_pre: Vec<Precondition>,
        extra_ops: Vec<CommitOp>,
        clear_pending_draft: bool,
    ) -> Result<StepCommitOutcome, CosError> {
        let now_ms = self.store.now_ms();
        let tctx = TransitionContext {
            run_id: &claim.run_id,
            provider_pkg: &claim.provider_pkg,
            loop_def: &claim.loop_def.def,
            graph: &claim.loop_def.graph,
            policy: &claim.policy.policy,
            run: &claim.run,
            ledger: &claim.ledger,
            runtime: &claim.runtime,
            child_split: claim.child_split,
            now_ms,
            max_consecutive_errors: self.config.max_consecutive_errors,
        };
        let mut decision = evaluate_transition(&tctx, output)?;
        if clear_pending_draft {
            decision.next_run.pending_draft_id = None;
            decision.next_runtime.pending_human = None;
        }
        decision.next_ledger.state_json = decision.next_runtime.to_value()?;

        let mut pre = vec![
            claim.lease.precondition(),
            Precondition::NodeVersion {
                id: claim.run_id.clone(),
                expected: claim.run_node.version,
            },
            claim.policy.precondition(),
            table_version_pre(TABLE_COS_BUDGET_LEDGER, &claim.run_id, claim.ledger.version),
        ];
        if let Some(ref pl) = claim.pump_lease {
            pre.push(pl.precondition());
        }
        pre.extend(extra_pre);

        let mut ops = extra_ops;
        let (staged_draft_id, inbox_id, command_id) = if let Some(ref plan) = decision.staged_draft
        {
            append_staged_draft_ops(
                plan,
                &claim.run_id,
                &claim.provider_pkg,
                &self.config.actor,
                &mut pre,
                &mut ops,
            )?;
            (
                Some(plan.draft_id.clone()),
                Some(plan.inbox_id.clone()),
                Some(plan.command_id.clone()),
            )
        } else {
            (None, None, None)
        };

        if let Some(ref spec) = decision.arm_timer {
            append_arm_timer_op(
                self.store.as_ref(),
                spec,
                &self.config.actor,
                now_ms,
                &mut pre,
                &mut ops,
            )?;
        }
        if decision.quiet {
            let stream_key = format!("run:{}", claim.run_id);
            append_quiet_watermark_op(
                self.store.as_ref(),
                &claim.run.scope_id,
                &stream_key,
                decision.next_run.step_seq,
                &self.config.actor,
                now_ms,
                (&mut pre, &mut ops),
            )?;
        }

        ops.push(CommitOp::PatchNode {
            id: claim.run_id.clone(),
            patch: decision.next_run.to_mutable_patch()?,
            actor: self.config.actor.clone(),
        });
        append_status_tag_ops(
            &claim.run_node,
            decision.next_status.as_str(),
            &self.config.actor,
            &mut ops,
        );
        ops.push(decision.next_ledger.to_put_op(&self.config.actor)?);
        ops.push(claim.lease.release_op(&self.config.actor));
        if decision.emit_transition_event && !decision.quiet {
            ops.push(self.transition_event_op(&claim.run_id, &decision));
        }

        let meta = CommitMeta {
            provenance: Some(provenance),
            ..CommitMeta::default()
        };
        let res = match self
            .store
            .commit_with_meta(&self.config.actor, &pre, &ops, &meta)
        {
            Ok(r) => r,
            Err(err) => return self.handle_step_commit_err(claim, err, now_ms),
        };
        let run_node = find_committed_node(self.store.as_ref(), &res, &claim.run_id)?;
        self.push_actions(&decision.actions);
        Ok(StepCommitOutcome::Committed {
            run_id: claim.run_id.clone(),
            run_version: run_node.version,
            status: decision.next_status,
            step: decision.next_run.current_step,
            staged_draft_id,
            inbox_id,
            command_id,
            quiet: decision.quiet,
            actions: decision.actions,
        })
    }

    /// Records a step failure, backing off with `GotoDelay` for retryable errors
    /// or flipping to `status:circuit_open` on non-retryable errors, exhausted
    /// `global_repairs`/budget, or `consecutive_errors >= max_consecutive_errors`.
    pub fn fail_step(
        &self,
        claim: &ClaimedStep,
        err: &StepError,
    ) -> Result<StepCommitOutcome, CosError> {
        self.fail_step_inner(claim, err, Vec::new(), Vec::new())
    }

    fn fail_step_inner(
        &self,
        claim: &ClaimedStep,
        err: &StepError,
        extra_pre: Vec<Precondition>,
        extra_ops: Vec<CommitOp>,
    ) -> Result<StepCommitOutcome, CosError> {
        let now_ms = self.store.now_ms();
        let mut next_run = claim.run.clone();
        let mut next_ledger = claim.ledger.clone();
        let mut next_rt = claim.runtime.clone();
        if let Some(tc) = err.usage.observed_trust_class {
            next_run.hwm_trust_class = next_run.hwm_trust_class.join(tc);
        }
        next_run.step_seq = next_run.step_seq.saturating_add(1);
        next_run.consecutive_errors = next_run.consecutive_errors.saturating_add(1);
        next_run.last_error = Some(truncate_text(&err.message, MAX_DESCRIPTION_BYTES));
        next_run.updated_at_ms = now_ms;
        next_rt.pending_wait = None;

        let max_err = claim
            .policy
            .policy
            .effective_max_consecutive_errors(self.config.max_consecutive_errors);
        let mut open_breaker =
            err.kind.is_non_retryable() || next_run.consecutive_errors >= max_err;
        if !open_breaker {
            let repair_cost = err.usage.repairs.saturating_add(1);
            match next_run.budget.try_debit(
                err.usage.tokens,
                err.usage.cost_micros,
                1,
                repair_cost,
            ) {
                Ok(b) => {
                    next_run.budget = b;
                    next_ledger.tokens_spent =
                        next_ledger.tokens_spent.saturating_add(err.usage.tokens);
                    next_ledger.cost_micros_spent = next_ledger
                        .cost_micros_spent
                        .saturating_add(err.usage.cost_micros);
                    next_ledger.steps_spent = next_ledger.steps_spent.saturating_add(1);
                    next_ledger.repairs_spent =
                        next_ledger.repairs_spent.saturating_add(repair_cost);
                }
                Err(msg) => {
                    open_breaker = true;
                    next_run.last_error = Some(truncate_text(
                        &format!("{}; budget_exhausted: {msg}", err.message),
                        MAX_DESCRIPTION_BYTES,
                    ));
                }
            }
        }
        next_ledger.state_json = next_rt.to_value()?;
        next_ledger.updated_at_ms = now_ms;

        let mut pre = vec![
            claim.lease.precondition(),
            Precondition::NodeVersion {
                id: claim.run_id.clone(),
                expected: claim.run_node.version,
            },
            claim.policy.precondition(),
            table_version_pre(TABLE_COS_BUDGET_LEDGER, &claim.run_id, claim.ledger.version),
        ];
        if let Some(ref pl) = claim.pump_lease {
            pre.push(pl.precondition());
        }
        pre.extend(extra_pre);

        let mut ops = extra_ops;
        let (next_status, actions) = if open_breaker {
            next_run.next_due_at_ms = None;
            (
                LoopRunStatus::CircuitOpen,
                vec![Action::Emit {
                    topic: EVENT_LOOP_TRANSITION.to_string(),
                    kind: EVENT_LOOP_TRANSITION.to_string(),
                    payload: json!({
                        "run_id": claim.run_id,
                        "scope_id": next_run.scope_id,
                        "status": LoopRunStatus::CircuitOpen.as_str(),
                        "step": next_run.current_step,
                        "error": next_run.last_error,
                    }),
                }],
            )
        } else {
            let cooldown = claim
                .policy
                .policy
                .effective_min_cooldown_ms(claim.loop_def.def.min_cooldown_ms);
            let backoff = failure_backoff_ms(next_run.consecutive_errors, cooldown);
            let due_at_ms = add_delay_ms(now_ms, backoff);
            next_run.next_due_at_ms = Some(due_at_ms);
            let spec = CosTimerSpec {
                timer_id: derive_timer_id(
                    &claim.run_id,
                    next_run.epoch,
                    next_run.step_seq,
                    TimerKind::GotoDelay,
                ),
                scope_id: next_run.scope_id.clone(),
                provider_pkg: claim.provider_pkg.clone(),
                run_id: claim.run_id.clone(),
                epoch: next_run.epoch,
                step_seq: next_run.step_seq,
                kind: TimerKind::GotoDelay,
                due_at_ms,
            };
            append_arm_timer_op(
                self.store.as_ref(),
                &spec,
                &self.config.actor,
                now_ms,
                &mut pre,
                &mut ops,
            )?;
            (
                LoopRunStatus::Sleeping,
                vec![Action::Schedule {
                    timer_id: spec.timer_id,
                    at_ms: due_at_ms,
                    topic: EVENT_TIMER_DUE.to_string(),
                    payload: json!({ "run_id": claim.run_id, "scope_id": next_run.scope_id }),
                }],
            )
        };

        ops.push(CommitOp::PatchNode {
            id: claim.run_id.clone(),
            patch: next_run.to_mutable_patch()?,
            actor: self.config.actor.clone(),
        });
        append_status_tag_ops(
            &claim.run_node,
            next_status.as_str(),
            &self.config.actor,
            &mut ops,
        );
        ops.push(next_ledger.to_put_op(&self.config.actor)?);
        ops.push(claim.lease.release_op(&self.config.actor));
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_LOOP_TRANSITION.to_string(),
            actor: self.config.actor.clone(),
            target: format!("node:{}", claim.run_id),
            payload: json!({
                "run_id": claim.run_id,
                "scope_id": next_run.scope_id,
                "status": next_status.as_str(),
                "step": next_run.current_step,
                "consecutive_errors": next_run.consecutive_errors,
                "error": next_run.last_error,
            }),
        });

        let res = match self
            .store
            .commit_with_meta(&self.config.actor, &pre, &ops, &request_meta())
        {
            Ok(r) => r,
            Err(err) => return self.handle_step_commit_err(claim, err, now_ms),
        };
        let run_node = find_committed_node(self.store.as_ref(), &res, &claim.run_id)?;
        self.push_actions(&actions);
        Ok(StepCommitOutcome::Committed {
            run_id: claim.run_id.clone(),
            run_version: run_node.version,
            status: next_status,
            step: next_run.current_step,
            staged_draft_id: None,
            inbox_id: None,
            command_id: None,
            quiet: false,
            actions,
        })
    }

    fn load_and_verify_draft_approval(
        &self,
        claim: &ClaimedStep,
        step: &ActuateDraftStep,
        now_ms: i64,
    ) -> Result<(PendingHuman, CosDraft, Node, AgentCommandNode, String), String> {
        if !step.requires_human_approval || step.execution_door != DoorClass::OneWay {
            return Err("actuate_draft step must require human approval and one_way door".into());
        }
        let pending = claim
            .runtime
            .pending_human
            .clone()
            .ok_or_else(|| "actuate_draft reached without pending PauseForHuman draft".to_string())?;
        if claim.run.pending_draft_id.as_deref() != Some(pending.draft_id.as_str()) {
            return Err("run.pending_draft_id does not match pending_human.draft_id".into());
        }
        let draft_node = read_live_node(self.store.as_ref(), &pending.draft_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("staged draft '{}' not found", pending.draft_id))?;
        let draft: CosDraft = serde_json::from_value(draft_node.body.clone())
            .map_err(|e| format!("invalid cos.draft '{}': {e}", pending.draft_id))?;
        if draft.execution_door != DoorClass::OneWay
            || draft.target_tool != step.target_tool
            || draft.scope_id != claim.run.scope_id
            || draft.loop_run_id != claim.run_id
        {
            return Err("staged draft binding mismatch (door/tool/scope/run)".into());
        }
        if draft.approval_decision != Some(DraftDecision::Approved) {
            return Err(format!("staged draft '{}' is not approved", pending.draft_id));
        }
        let approved_by = draft
            .approved_by
            .clone()
            .ok_or_else(|| "staged draft missing approved_by".to_string())?;
        if !is_human_principal(&approved_by)
            || !approved_by.eq_ignore_ascii_case(&draft.approver_principal)
        {
            return Err(format!(
                "staged draft approved_by '{approved_by}' is not designated human approver '{}'",
                draft.approver_principal
            ));
        }
        let cmd_node = read_live_node(self.store.as_ref(), &pending.command_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("approved agent_command '{}' not found", pending.command_id))?;
        let edges = read_outgoing_edges(
            self.store.as_ref(),
            &pending.command_id,
            EDGE_COMMAND_ASSIGNED_TO,
        )
        .map_err(|e| e.to_string())?;
        let cmd = AgentCommandNode::from_node_and_edges(&cmd_node, &edges)?;
        if cmd.door != DoorClass::OneWay || cmd.op != CMD_COS_DRAFT_EXECUTE {
            return Err(format!(
                "agent_command '{}' must be one_way op '{CMD_COS_DRAFT_EXECUTE}'",
                cmd.id
            ));
        }
        // Verify both the live draft-derived params and stored command params
        // via `verify_one_way_approval` so a 1-byte mutation of either fails closed.
        let live_params = build_draft_command_params(&pending.draft_id, &draft);
        let mut live_cmd = cmd.clone();
        live_cmd.params = live_params.clone();
        self.approval_verifier
            .verify_one_way_approval(&self.store, &live_cmd, now_ms)
            .map_err(|e| format!("{}: {}", e.code, e.message))?;
        self.approval_verifier
            .verify_one_way_approval(&self.store, &cmd, now_ms)
            .map_err(|e| format!("{}: {}", e.code, e.message))?;

        let actual_payload_sha = draft.compute_payload_sha256();
        let live_params_sha = sha256_hex_json(&live_params);
        if actual_payload_sha != draft.payload_sha256
            || draft.approved_digest.as_deref() != Some(actual_payload_sha.as_str())
            || actual_payload_sha != pending.payload_sha256
            || live_params_sha != pending.params_sha256
            || cmd.params != live_params
        {
            return Err("staged draft payload_sha256/params_sha256 mismatch after approval".into());
        }
        Ok((pending, draft, cmd_node, cmd, approved_by))
    }

    fn execute_actuate_step(
        &self,
        claim: &ClaimedStep,
        step: &ActuateDraftStep,
        executor: &dyn CosStepExecutor,
    ) -> Result<StepCommitOutcome, CosError> {
        let now_ms = self.store.now_ms();
        if let Some(ref pending) = claim.runtime.pending_human {
            let expected_op_id = derive_draft_client_op_id(
                &claim.run.scope_id,
                &pending.draft_id,
                &pending.payload_sha256,
            );
            if let Ok(Some(rec)) = self.store.op_status(
                &self.config.actor,
                &expected_op_id,
                &self.config.boot_id,
            ) {
                if matches!(rec.status, OpStatusKind::Pending | OpStatusKind::Unknown) {
                    return self.fail_step(
                        claim,
                        &StepError::new(
                            StepFailureKind::ExecutionUnknown,
                            format!(
                                "{E_EXECUTION_UNKNOWN}: client_op_id '{expected_op_id}' is '{}'; refusing auto-retry",
                                rec.status.as_str()
                            ),
                        ),
                    );
                }
            }
        }
        let (pending, draft, cmd_node, cmd, approved_by) =
            match self.load_and_verify_draft_approval(claim, step, now_ms) {
                Ok(tuple) => tuple,
                Err(reason) => {
                    return self.fail_step(
                        claim,
                        &StepError::new(StepFailureKind::OneWayDenied, reason),
                    );
                }
            };

        // Re-check Scope policy immediately before reserving/actuating externally.
        match read_cos_scope_policy(self.store.as_ref(), &claim.run.scope_id) {
            Ok(snap) if snap.policy.paused => {
                return self.park_after_policy_pause(claim, snap.version, now_ms);
            }
            Ok(snap) if snap.version != claim.policy.version => {
                return Err(CosError::at(
                    CosErrorCode::CasConflict,
                    &snap.node_id,
                    "scope policy changed before one_way actuation",
                ));
            }
            Err(_) => {
                let ver = read_live_node(self.store.as_ref(), &claim.policy.node_id)
                    .ok()
                    .flatten()
                    .map_or(0, |n| n.version);
                return self.park_after_policy_pause(claim, ver, now_ms);
            }
            Ok(_) => {}
        }

        let client_op_id = draft.client_op_id.clone().unwrap_or_else(|| {
            derive_draft_client_op_id(&draft.scope_id, &pending.draft_id, &draft.payload_sha256)
        });
        let reserved = self
            .store
            .reserve_op(
                &self.config.actor,
                &client_op_id,
                &self.config.boot_id,
                &pending.params_sha256,
            )
            .map_err(|err| map_commit_err(&client_op_id, err))?;

        match reserved {
            OpReserveResult::Existing { record } => match record.status {
                OpStatusKind::Committed => {
                    let transition = if step.allow_done {
                        LoopTransition::Done {
                            outcome: LoopOutcome::Completed,
                            summary: format!("idempotent replay of committed op {client_op_id}"),
                        }
                    } else if let Some(next) = step.allowed_next.first() {
                        LoopTransition::Goto {
                            step: next.clone(),
                            delay_ms: 0,
                            reason: format!("idempotent replay of committed op {client_op_id}"),
                        }
                    } else {
                        LoopTransition::Done {
                            outcome: LoopOutcome::Completed,
                            summary: format!("idempotent replay of committed op {client_op_id}"),
                        }
                    };
                    let out = StepOutput::new(transition);
                    self.complete_step_inner(
                        claim,
                        &out,
                        CommitProvenance::Request,
                        Vec::new(),
                        Vec::new(),
                        true,
                    )
                }
                OpStatusKind::Pending | OpStatusKind::Unknown => self.fail_step(
                    claim,
                    &StepError::new(
                        StepFailureKind::ExecutionUnknown,
                        format!(
                            "{E_EXECUTION_UNKNOWN}: client_op_id '{client_op_id}' is '{}'; refusing auto-retry",
                            record.status.as_str()
                        ),
                    ),
                ),
                OpStatusKind::Rejected => self.fail_step(
                    claim,
                    &StepError::new(
                        StepFailureKind::OneWayDenied,
                        format!("client_op_id '{client_op_id}' was previously rejected"),
                    ),
                ),
            },
            OpReserveResult::Reserved => {
                let req = ActuateDraftRequest {
                    run_id: claim.run_id.clone(),
                    scope_id: claim.run.scope_id.clone(),
                    provider_pkg: claim.provider_pkg.clone(),
                    loop_id: claim.loop_id.clone(),
                    step: step.clone(),
                    draft_id: pending.draft_id.clone(),
                    draft,
                    command: cmd,
                    client_op_id: client_op_id.clone(),
                    approved_by,
                    execution_door: DoorClass::OneWay,
                    fencing_token: claim.lease.fencing_token,
                };
                match executor.execute_actuate_draft(&req) {
                    Ok(act_out) => {
                        let _ = self
                            .store
                            .complete_op(
                                &self.config.actor,
                                &client_op_id,
                                &self.config.boot_id,
                                OpCompletion::Committed {
                                    seq: None,
                                    outcome: act_out.result.clone(),
                                },
                            )
                            .map_err(|err| map_commit_err(&client_op_id, err))?;
                        let finished_ms = self.store.now_ms();
                        let extra_pre = vec![Precondition::NodeVersion {
                            id: cmd_node.id.clone(),
                            expected: cmd_node.version,
                        }];
                        let mut extra_ops = vec![CommitOp::PatchNode {
                            id: cmd_node.id.clone(),
                            patch: json!({
                                "claimed_by": self.config.actor,
                                "fencing_token": claim.lease.fencing_token,
                                "started_at_ms": now_ms,
                                "finished_at_ms": finished_ms,
                                "result": act_out.result,
                            }),
                            actor: self.config.actor.clone(),
                        }];
                        append_status_tag_ops(
                            &cmd_node,
                            AgentCommandStatus::Succeeded.as_str(),
                            &self.config.actor,
                            &mut extra_ops,
                        );
                        let step_out =
                            StepOutput::new(act_out.transition).with_usage(act_out.usage);
                        self.complete_step_inner(
                            claim,
                            &step_out,
                            CommitProvenance::Request,
                            extra_pre,
                            extra_ops,
                            true,
                        )
                    }
                    Err(err) => {
                        let (recorded_err, cmd_err) = if err.kind.is_ambiguous_one_way() {
                            let _ = self
                                .store
                                .fail_op_unknown(
                                    &self.config.actor,
                                    &client_op_id,
                                    &self.config.boot_id,
                                )
                                .map_err(|e| map_commit_err(&client_op_id, e))?;
                            let msg = format!("{E_EXECUTION_UNKNOWN}: {}", err.message);
                            (
                                StepError::new(StepFailureKind::ExecutionUnknown, msg.clone()),
                                AgentCommandError::new(E_EXECUTION_UNKNOWN, msg),
                            )
                        } else {
                            let _ = self
                                .store
                                .complete_op(
                                    &self.config.actor,
                                    &client_op_id,
                                    &self.config.boot_id,
                                    OpCompletion::Rejected {
                                        error: err.message.clone(),
                                        outcome: None,
                                    },
                                )
                                .map_err(|e| map_commit_err(&client_op_id, e))?;
                            let cmd_e =
                                AgentCommandError::new("E_COS_ACTUATE_REJECTED", &err.message);
                            (
                                StepError::new(StepFailureKind::OneWayDenied, err.message),
                                cmd_e,
                            )
                        };
                        let finished_ms = self.store.now_ms();
                        let extra_pre = vec![Precondition::NodeVersion {
                            id: cmd_node.id.clone(),
                            expected: cmd_node.version,
                        }];
                        let mut extra_ops = vec![CommitOp::PatchNode {
                            id: cmd_node.id.clone(),
                            patch: json!({
                                "claimed_by": self.config.actor,
                                "fencing_token": claim.lease.fencing_token,
                                "started_at_ms": now_ms,
                                "finished_at_ms": finished_ms,
                                "error": cmd_err,
                            }),
                            actor: self.config.actor.clone(),
                        }];
                        append_status_tag_ops(
                            &cmd_node,
                            AgentCommandStatus::Failed.as_str(),
                            &self.config.actor,
                            &mut extra_ops,
                        );
                        self.fail_step_inner(claim, &recorded_err, extra_pre, extra_ops)
                    }
                }
            }
        }
    }

    /// Executes and commits one previously claimed step.
    pub fn execute_claimed_step(
        &self,
        claim: &ClaimedStep,
        executor: &dyn CosStepExecutor,
    ) -> Result<StepCommitOutcome, CosError> {
        if let Some(ref msg) = claim.preflight_budget_error {
            return self.fail_step(claim, &StepError::new(StepFailureKind::PolicyDenied, msg));
        }
        match &claim.step {
            LoopStep::Probe(probe) => {
                let req = ProbeStepRequest {
                    run_id: claim.run_id.clone(),
                    scope_id: claim.run.scope_id.clone(),
                    provider_pkg: claim.provider_pkg.clone(),
                    loop_id: claim.loop_id.clone(),
                    acting_mode: ActingMode::AgentSelf,
                    step: probe.clone(),
                    run: claim.run.clone(),
                    fencing_token: claim.lease.fencing_token,
                };
                match executor.execute_probe(&req) {
                    Ok(out) => self.complete_step(claim, &out),
                    Err(err) => self.fail_step(claim, &err),
                }
            }
            LoopStep::Wait(wait) => {
                let out = StepOutput::new(LoopTransition::WaitForEvent {
                    matcher: crate::loop_sm::EventMatcher {
                        trigger_id: wait.matcher_trigger.clone(),
                        event_kinds: Vec::new(),
                        subject_key: claim.run.subject_key.clone(),
                    },
                    timeout_ms: wait.timeout_ms,
                    on_event: wait.on_event.clone(),
                    on_timeout: wait.on_timeout.clone(),
                });
                self.complete_step(claim, &out)
            }
            LoopStep::Agent(agent) => {
                let Some((_, child_budget)) = claim.child_split else {
                    return self.fail_step(
                        claim,
                        &StepError::new(
                            StepFailureKind::PolicyDenied,
                            "budget_exhausted: missing agent child ScopeBudget split",
                        ),
                    );
                };
                let req = AgentStepRequest {
                    run_id: claim.run_id.clone(),
                    scope_id: claim.run.scope_id.clone(),
                    provider_pkg: claim.provider_pkg.clone(),
                    loop_id: claim.loop_id.clone(),
                    acting_mode: ActingMode::AgentSelf,
                    context_mode: agent.context_mode,
                    step: agent.clone(),
                    allowed_tools: claim.allowed_agent_tools.clone(),
                    tool_policy: self.config.tool_policy.clone(),
                    child_budget,
                    run: claim.run.clone(),
                    fencing_token: claim.lease.fencing_token,
                };
                match executor.execute_agent(&req) {
                    Ok(out) => self.complete_step(claim, &out),
                    Err(err) => self.fail_step(claim, &err),
                }
            }
            LoopStep::ActuateDraft(act) => self.execute_actuate_step(claim, act, executor),
        }
    }

    fn collect_known_scopes(&self) -> Result<BTreeSet<String>, CosError> {
        let mut scopes = BTreeSet::new();
        for node in read_nodes_by_tag(self.store.as_ref(), NODE_KIND_LOOP_RUN)? {
            if let Some(s) = node.body.get("scope_id").and_then(Value::as_str) {
                scopes.insert(s.to_string());
            }
        }
        if let Some(rows) =
            try_table_query(self.store.as_ref(), &cos_coalesce_spec(), TableQuery::new())?
        {
            for row in &rows {
                if let Ok(s) = req_text(row, crate::TABLE_COS_COALESCE, "scope_id") {
                    scopes.insert(s);
                }
            }
        }
        Ok(scopes)
    }

    /// Runs one multiplexed pump pass across all Scopes and packages under
    /// `lease:cos:pump:<store_uid>`.
    pub fn tick(&self, executor: &dyn CosStepExecutor) -> Result<PumpTickReport, CosError> {
        let mut report = PumpTickReport::default();
        if is_maintenance_draining(self.store.as_ref()) {
            report.draining = true;
            return Ok(report);
        }
        let Some(pump_lease) = self.claim_or_renew_pump_lease()? else {
            return Ok(report);
        };
        report.lease_held = true;
        report.pump_fencing_token = Some(pump_lease.fencing_token);

        // 1. Evaluate per-Scope `policy:scope:<id>:cos` (fail-closed on malformed).
        let scopes = self.collect_known_scopes()?;
        let mut blocked_scopes = BTreeSet::new();
        let mut active_scopes = Vec::new();
        for scope_id in &scopes {
            match read_cos_scope_policy(self.store.as_ref(), scope_id) {
                Ok(snap) if snap.policy.paused => {
                    blocked_scopes.insert(scope_id.clone());
                    match self.sync_scope_policy(scope_id) {
                        Ok(sr) => {
                            report.paused_runs.extend(sr.paused_runs);
                            report.actions.extend(sr.actions);
                        }
                        Err(e) => report.errors.push(e),
                    }
                }
                Ok(_) => active_scopes.push(scope_id.clone()),
                Err(e) => {
                    blocked_scopes.insert(scope_id.clone());
                    report.errors.push(e);
                }
            }
        }

        // 2. Flush due coalesced wakes FIRST so buffered events win single-catchup
        //    over overdue `wait_timeout` timers when a paused Scope resumes.
        let now_ms = self.store.now_ms();
        let disabled_providers = BTreeSet::new();
        if try_table_query(
            self.store.as_ref(),
            &cos_coalesce_spec(),
            TableQuery::new().limit(1),
        )?
        .is_some_and(|rows| !rows.is_empty())
        {
            let flush = self.ingress.flush_due(
                &FlushOpts {
                    limit: DEFAULT_FLUSH_LIMIT,
                    min_cooldown_ms: 0,
                    paused_scopes: &blocked_scopes,
                    disabled_providers: &disabled_providers,
                    emit_events: false,
                },
                now_ms,
            )?;
            for wake in &flush.wakes {
                match self.deliver_wake(wake) {
                    Ok(WakeDeliveryOutcome::Started { .. } | WakeDeliveryOutcome::Advanced { .. }) => {
                        report.wakes_delivered += 1;
                    }
                    Ok(_) => {}
                    Err(e) => report.errors.push(e),
                }
            }
        }

        // 3. Resume any remaining `scope_paused` runs in unpaused Scopes.
        for scope_id in &active_scopes {
            match self.sync_scope_policy(scope_id) {
                Ok(sr) => {
                    report.resumed_runs.extend(sr.resumed_runs);
                    report.actions.extend(sr.actions);
                }
                Err(e) => report.errors.push(e),
            }
        }

        // 4. Fire due armed `cos_timers`.
        let now_ms = self.store.now_ms();
        for timer in try_read_armed_timers(self.store.as_ref())? {
            if timer.due_at_ms > now_ms {
                break;
            }
            if blocked_scopes.contains(&timer.scope_id) {
                continue;
            }
            match self.fire_one_timer(timer, now_ms) {
                Ok(true) => report.timers_fired += 1,
                Ok(false) => {}
                Err(e) => report.errors.push(e),
            }
        }

        // 5. Claim and execute up to `max_steps_per_tick` ready (or expired-lease
        //    running) steps across all Scopes and packages.
        let mut skipped_runs = BTreeSet::new();
        while report.steps_executed < self.config.max_steps_per_tick {
            if is_maintenance_draining(self.store.as_ref()) {
                report.draining = true;
                break;
            }
            let candidates = read_nodes_by_tag(self.store.as_ref(), NODE_KIND_LOOP_RUN)?;
            let mut progressed = false;
            for node in candidates {
                if report.steps_executed >= self.config.max_steps_per_tick {
                    break;
                }
                if skipped_runs.contains(&node.id) {
                    continue;
                }
                let Some(scope_id) = node.body.get("scope_id").and_then(Value::as_str) else {
                    skipped_runs.insert(node.id);
                    continue;
                };
                if blocked_scopes.contains(scope_id) {
                    continue;
                }
                let Ok(status) = decode_run_status(&node) else {
                    skipped_runs.insert(node.id);
                    continue;
                };
                if !matches!(status, LoopRunStatus::Ready | LoopRunStatus::Running) {
                    continue;
                }
                let claim = match self.claim_step_with_pump_lease(&node.id, Some(&pump_lease)) {
                    Ok(Some(c)) => c,
                    Ok(None) => {
                        skipped_runs.insert(node.id);
                        continue;
                    }
                    Err(e) => {
                        report.errors.push(e);
                        skipped_runs.insert(node.id);
                        continue;
                    }
                };
                progressed = true;
                match self.execute_claimed_step(&claim, executor) {
                    Ok(outcome) => {
                        report.steps_executed += 1;
                        match &outcome {
                            StepCommitOutcome::Committed { quiet, actions, .. } => {
                                if *quiet {
                                    report.quiet_steps += 1;
                                }
                                report.actions.extend(actions.iter().cloned());
                            }
                            StepCommitOutcome::ParkedScopePaused {
                                run_id, actions, ..
                            } => {
                                report.paused_runs.push(run_id.clone());
                                report.actions.extend(actions.iter().cloned());
                                blocked_scopes.insert(claim.run.scope_id.clone());
                            }
                        }
                        report.outcomes.push(outcome);
                    }
                    Err(e) => {
                        report.errors.push(e);
                        skipped_runs.insert(node.id);
                    }
                }
            }
            if !progressed {
                break;
            }
        }
        Ok(report)
    }

    /// Spawns the **single** multiplexed `imp-cos-pump` OS thread.
    pub fn spawn_pump(
        self: Arc<Self>,
        executor: Arc<dyn CosStepExecutor>,
    ) -> Result<CosPumpHandle, CosError> {
        let signal = Arc::new(PumpSignal {
            state: Mutex::new(PumpSignalState {
                stop: false,
                woken: false,
            }),
            cv: Condvar::new(),
            ticks: AtomicU64::new(0),
            active_threads: AtomicUsize::new(1),
        });
        let waker = CosPumpWaker {
            signal: Arc::clone(&signal),
        };
        let sig_thread = Arc::clone(&signal);
        let poll = self.config.poll_interval;
        let last_error: Arc<Mutex<Option<CosError>>> = Arc::new(Mutex::new(None));
        let err_thread = Arc::clone(&last_error);
        let handle = thread::Builder::new()
            .name(COS_PUMP_THREAD_NAME.to_string())
            .spawn(move || {
                loop {
                    {
                        let mut st = lock_or_recover(&sig_thread.state);
                        if st.stop {
                            break;
                        }
                        if !st.woken {
                            let (guard, _) = sig_thread
                                .cv
                                .wait_timeout(st, poll)
                                .unwrap_or_else(|e| e.into_inner());
                            st = guard;
                        }
                        if st.stop {
                            break;
                        }
                        st.woken = false;
                    }
                    if let Err(err) = self.tick(executor.as_ref()) {
                        *lock_or_recover(&err_thread) = Some(err);
                    }
                    {
                        let _st = lock_or_recover(&sig_thread.state);
                        sig_thread.ticks.fetch_add(1, Ordering::Release);
                        sig_thread.cv.notify_all();
                    }
                }
                sig_thread.active_threads.store(0, Ordering::Release);
            })
            .map_err(|err| {
                signal.active_threads.store(0, Ordering::Release);
                CosError::at(CosErrorCode::Io, COS_PUMP_THREAD_NAME, err.to_string())
            })?;
        let thread_id = handle.thread().id();
        Ok(CosPumpHandle {
            waker,
            thread_id,
            last_error,
            join: Some(handle),
        })
    }
}

struct PumpSignalState {
    stop: bool,
    woken: bool,
}

struct PumpSignal {
    state: Mutex<PumpSignalState>,
    cv: Condvar,
    ticks: AtomicU64,
    active_threads: AtomicUsize,
}

/// Cloneable wake handle for the single multiplexed CoS pump thread.
#[derive(Clone)]
pub struct CosPumpWaker {
    signal: Arc<PumpSignal>,
}

impl CosPumpWaker {
    /// Signals the pump thread to run a tick asynchronously.
    pub fn wake(&self) {
        let mut st = lock_or_recover(&self.signal.state);
        st.woken = true;
        self.signal.cv.notify_all();
    }

    pub fn ticks_completed(&self) -> u64 {
        self.signal.ticks.load(Ordering::Acquire)
    }

    pub fn active_thread_count(&self) -> usize {
        self.signal.active_threads.load(Ordering::Acquire)
    }
}

/// Owning handle to the single multiplexed `imp-cos-pump` thread (joins on drop).
pub struct CosPumpHandle {
    waker: CosPumpWaker,
    thread_id: ThreadId,
    last_error: Arc<Mutex<Option<CosError>>>,
    join: Option<JoinHandle<()>>,
}

impl CosPumpHandle {
    pub fn waker(&self) -> CosPumpWaker {
        self.waker.clone()
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    pub fn active_thread_count(&self) -> usize {
        self.waker.active_thread_count()
    }

    pub fn ticks_completed(&self) -> u64 {
        self.waker.ticks_completed()
    }

    pub fn last_error(&self) -> Option<CosError> {
        lock_or_recover(&self.last_error).clone()
    }

    pub fn wake(&self) {
        self.waker.wake();
    }

    /// Wakes the pump and waits until at least one new tick finishes (or `timeout`).
    pub fn wake_and_wait(&self, timeout: Duration) -> bool {
        let target = self.ticks_completed().saturating_add(1);
        self.wake();
        self.wait_for_ticks(target, timeout)
    }

    pub fn wait_for_ticks(&self, min_ticks: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = lock_or_recover(&self.waker.signal.state);
        while self.waker.ticks_completed() < min_ticks {
            if st.stop {
                return false;
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, _) = self
                .waker
                .signal
                .cv
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        true
    }

    /// Stops and joins the single pump thread.
    pub fn stop(&mut self) {
        {
            let mut st = lock_or_recover(&self.waker.signal.state);
            st.stop = true;
            self.waker.signal.cv.notify_all();
        }
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

impl Drop for CosPumpHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Configuration for [`CosProtocol`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CosProtocolConfig {
    pub agent_id: String,
    pub pump: CosPumpConfig,
}

impl CosProtocolConfig {
    pub fn new(
        actor: impl Into<String>,
        boot_id: impl Into<String>,
        store_uid: impl Into<String>,
    ) -> Self {
        Self {
            agent_id: DEFAULT_COORDINATOR_AGENT_ID.to_string(),
            pump: CosPumpConfig::new(actor, boot_id, store_uid),
        }
    }

    pub fn with_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = agent_id.into();
        self
    }
}

/// In-process `packages/cos` implementation of [`impromptu_core::protocol::Protocol`].
///
/// `on(&event)` never executes step transitions synchronously (avoiding
/// `store.commit.after` recursion storms); it wakes the single multiplexed pump
/// and emits validated `Spawn` / `Cancel` / `Schedule` / `Emit` actions.
pub struct CosProtocol {
    agent_id: AgentId,
    engine: Arc<CosLoopEngine>,
    waker: Mutex<Option<CosPumpWaker>>,
}

impl CosProtocol {
    pub fn new(store: Arc<dyn StoreBackend>, config: CosProtocolConfig) -> Result<Self, CosError> {
        let agent_id = AgentId::new(&config.agent_id)
            .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "agent_id", msg))?;
        if agent_id.as_str().contains(':') {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "agent_id",
                "protocol-local agent_id must not contain ':'",
            ));
        }
        let engine = Arc::new(CosLoopEngine::new(store, config.pump)?);
        Ok(Self {
            agent_id,
            engine,
            waker: Mutex::new(None),
        })
    }

    pub fn with_approval_verifier(mut self, verifier: Arc<dyn OneWayApprovalVerifier>) -> Self {
        let engine = (*self.engine).clone().with_approval_verifier(verifier);
        self.engine = Arc::new(engine);
        self
    }

    pub fn engine(&self) -> &Arc<CosLoopEngine> {
        &self.engine
    }

    pub fn attach_waker(&self, waker: CosPumpWaker) {
        *lock_or_recover(&self.waker) = Some(waker);
    }

    /// Starts the single multiplexed pump thread and attaches its waker.
    /// Rejects starting a second concurrent pump thread on the same protocol.
    pub fn start_pump(&self, executor: Arc<dyn CosStepExecutor>) -> Result<CosPumpHandle, CosError> {
        let mut guard = lock_or_recover(&self.waker);
        if guard
            .as_ref()
            .is_some_and(|w| w.active_thread_count() > 0)
        {
            return Err(CosError::at(
                CosErrorCode::InvalidState,
                COS_PUMP_THREAD_NAME,
                "CosProtocol already has an active multiplexed pump thread",
            ));
        }
        let handle = Arc::clone(&self.engine).spawn_pump(executor)?;
        *guard = Some(handle.waker());
        Ok(handle)
    }

    fn wake_pump(&self) {
        if let Some(w) = lock_or_recover(&self.waker).clone() {
            w.wake();
        }
    }

    fn cancel_actions_for_scope(&self, scope_id: &str, reason: &str) -> Vec<Action> {
        let mut out = Vec::new();
        let Ok(nodes) = read_nodes_by_tag(self.engine.store.as_ref(), NODE_KIND_LOOP_RUN) else {
            return out;
        };
        for node in nodes {
            if node.body.get("scope_id").and_then(Value::as_str) != Some(scope_id) {
                continue;
            }
            if let Ok(status) = decode_run_status(&node) {
                if status.is_pausable_by_scope() || status == LoopRunStatus::Running {
                    out.push(Action::Cancel {
                        target: node.id,
                        reason: reason.to_string(),
                    });
                }
            }
        }
        out
    }

    fn handle_step_spawn_event(&self, payload: &Value) -> Vec<Action> {
        let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Ok(loaded) = load_run(self.engine.store.as_ref(), run_id) else {
            return Vec::new();
        };
        match read_cos_scope_policy(self.engine.store.as_ref(), &loaded.run.scope_id) {
            Ok(snap) if !snap.policy.paused => {}
            _ => {
                return vec![Action::Cancel {
                    target: run_id.to_string(),
                    reason: PAUSE_REASON_SCOPE_PAUSED.to_string(),
                }];
            }
        }
        if !matches!(loaded.status, LoopRunStatus::Ready | LoopRunStatus::Running) {
            return Vec::new();
        }
        let Ok(loop_def) = load_loop_def(self.engine.store.as_ref(), &loaded.run.loop_def_id)
        else {
            return Vec::new();
        };
        let Some(LoopStep::Agent(agent_step)) = loop_def
            .def
            .steps
            .iter()
            .find(|s| s.id() == loaded.run.current_step)
        else {
            return Vec::new();
        };
        let Ok(allowed) =
            validate_agent_step_tools(agent_step, &self.engine.config.tool_policy)
        else {
            return Vec::new();
        };
        let now_ms = self.engine.store.now_ms();
        let req = ChildBudgetRequest::clamped_for(
            &loaded.run.budget,
            self.engine.config.agent_child_max_tokens,
            agent_step.timeout_ms,
            now_ms,
        );
        let Ok((_, child_budget)) = reserve_agent_child_budget(&loaded.run.budget, &req) else {
            return Vec::new();
        };
        vec![build_agent_spawn_action(
            &loaded.run.scope_id,
            run_id,
            agent_step,
            &allowed,
            &self.engine.config.tool_policy,
            Some(&child_budget),
        )]
    }
}

fn schema_value<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }))
}

impl Protocol for CosProtocol {
    fn bind(&self) -> Binding {
        let tools = vec![
            ToolSpec::new(
                COS_STEP_RETURN_TOOL,
                "Return a typed LoopTransition (goto, wait_for_event, pause_for_human, or done) from a bounded CoS agent step.",
                schema_value::<LoopTransition>(),
            )
            .with_door(DoorClass::Read),
            ToolSpec::new(
                COS_LOOP_CONTROL_TOOL,
                "Submit a human-verified cos/control action (pause/resume/cancel/reset_breaker/kick/approve_draft/reject_draft/edit_draft).",
                schema_value::<CosControlReq>(),
            )
            .with_door(DoorClass::TwoWay),
        ];
        Binding {
            agent_id: self.agent_id.clone(),
            pinned_instructions: PROTOCOL_MD.to_string(),
            tools,
        }
    }

    fn on(&self, event: &Event) -> Vec<Action> {
        let mut actions = self.engine.drain_actions();
        match event.kind.as_str() {
            EVENT_SCOPE_PAUSED => {
                if let Some(scope_id) = event.payload.get("scope_id").and_then(Value::as_str) {
                    actions.extend(
                        self.cancel_actions_for_scope(scope_id, PAUSE_REASON_SCOPE_PAUSED),
                    );
                }
                self.wake_pump();
            }
            EVENT_STEP_SPAWN => {
                actions.extend(self.handle_step_spawn_event(&event.payload));
            }
            EVENT_TRIGGER_FIRED
            | EVENT_TIMER_DUE
            | EVENT_LOOP_TRANSITION
            | EVENT_DRAFT_RESOLVED
            | EVENT_LOOP_CONTROL => {
                self.wake_pump();
            }
            _ => {}
        }
        actions
    }
}
