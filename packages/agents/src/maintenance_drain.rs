//! Store-backed `system:maintenance` (`draining`) awareness, cooperative turn parking onto
//! [`StoreTurnJournal`], `status:queued` draft preservation, and startup rehydration scan
//! (`specs/self-update-and-hot-reload.md` §6.1–6.3, §9 `U4`, `INV-UPD-04`).

use crate::command_loop::{
    AgentCommandStatus, StoreTurnJournal, AGENT_COMMAND_KIND, MAX_COMMAND_SCAN_LIMIT,
};
use crate::queued_inputs::{
    list_all_queued_inputs_for_agent, QueuedInputRecord, QueuedInputStatus,
};
use impromptu_core::agent::{
    reconstruct_and_resume, turn_lease_node_id, MaintenanceDrainOutcome, MaintenanceDrainTurn,
    MaintenanceMode, MaintenanceState, RecoveryDecision, RecoveryPollConfig, ToolCall,
    ToolReplaySafety, ToolResult, TurnCheckpointState, TurnLeaseError, TurnLeaseHandle, TurnPhase,
    SYSTEM_MAINTENANCE_KIND, SYSTEM_MAINTENANCE_NODE_ID, TURN_CHECKPOINT_KIND,
};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, EventFilter, EventQuery, FieldType,
    GraphSchemaRegistry, Node, NodeKind, NodeQuery, NodeSchema, Precondition, StoreBackend,
    StoreBackendExt, OMITTED_ACTOR,
};
use impromptu_core::tool::DoorClass;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Returned when a caller attempts to start a new turn while `system:maintenance` is `draining`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceTurnBlockedError {
    pub message: String,
    pub retry_after_secs: u64,
    pub maintenance_header: &'static str,
}

impl std::fmt::Display for MaintenanceTurnBlockedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (Retry-After: {}s, X-Imp-Maintenance: {})",
            self.message, self.retry_after_secs, self.maintenance_header
        )
    }
}

impl std::error::Error for MaintenanceTurnBlockedError {}

/// Registers the `system_maintenance` node schema for strict-schema Stores.
pub fn register_maintenance_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    if reg.node_schema(SYSTEM_MAINTENANCE_KIND).is_none() {
        let s = NodeSchema::new(NodeKind::new(SYSTEM_MAINTENANCE_KIND)?)
            .with_required_fields(["mode", "updated_at_ms"])
            .with_field_type("mode", FieldType::NonEmptyString)
            .with_field_type("updated_at_ms", FieldType::Integer);
        reg.register_node(s)?;
    }
    Ok(())
}

/// Reads and parses `system:maintenance` from `store` (returns `Live` if missing/deleted).
pub fn read_maintenance_state(store: &dyn StoreBackend) -> Result<MaintenanceState, String> {
    let now_ms = store.now_ms();
    let Some(node) = store
        .node_get(SYSTEM_MAINTENANCE_NODE_ID)
        .map_err(|e| format!("read {SYSTEM_MAINTENANCE_NODE_ID}: {e}"))?
        .filter(|n| !n.deleted)
    else {
        return Ok(MaintenanceState::live(now_ms));
    };
    let state: MaintenanceState = serde_json::from_value(node.body.clone())
        .map_err(|e| format!("invalid {SYSTEM_MAINTENANCE_NODE_ID} body: {e}"))?;
    Ok(state)
}

/// Returns `true` if `system:maintenance` is currently `draining` (fails closed on parse error).
pub fn is_maintenance_draining(store: &dyn StoreBackend) -> bool {
    match read_maintenance_state(store) {
        Ok(st) => st.is_draining(),
        Err(_) => true,
    }
}

/// Gate rejecting new turn starts while `system:maintenance` is `draining` (`503`, `Retry-After: 5`).
pub fn ensure_turn_start_allowed(store: &dyn StoreBackend) -> Result<(), MaintenanceTurnBlockedError> {
    if is_maintenance_draining(store) {
        return Err(MaintenanceTurnBlockedError {
            message: "system:maintenance is draining; new turns paused for self-update".into(),
            retry_after_secs: 5,
            maintenance_header: "draining",
        });
    }
    Ok(())
}

/// Commits `system:maintenance` with `mode = "draining"` using `NodeVersion` CAS.
pub fn set_maintenance_draining(
    store: &dyn StoreBackend,
    caller_principal: &str,
    run_id: &str,
    target_slot: Option<&str>,
    drain_timeout_secs: Option<u64>,
    unsafe_tool_grace_secs: Option<u64>,
) -> Result<MaintenanceState, CommitError> {
    let run_clean = run_id.trim();
    if run_clean.is_empty() {
        return Err(CommitError::Validation(
            "maintenance run_id must not be empty".into(),
        ));
    }
    let now_ms = store.now_ms();
    let state = MaintenanceState::draining(
        run_clean,
        target_slot
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        now_ms,
        drain_timeout_secs,
        unsafe_tool_grace_secs,
    );
    upsert_maintenance_state(store, caller_principal, &state)?;
    Ok(state)
}

/// Clears `system:maintenance` back to `mode = "live"` using `NodeVersion` CAS.
pub fn clear_maintenance_state(
    store: &dyn StoreBackend,
    caller_principal: &str,
) -> Result<MaintenanceState, CommitError> {
    let state = MaintenanceState::live(store.now_ms());
    upsert_maintenance_state(store, caller_principal, &state)?;
    Ok(state)
}

fn upsert_maintenance_state(
    store: &dyn StoreBackend,
    caller_principal: &str,
    state: &MaintenanceState,
) -> Result<(), CommitError> {
    let existing = store
        .node_get(SYSTEM_MAINTENANCE_NODE_ID)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted);
    let body = serde_json::to_value(state)
        .map_err(|e| CommitError::Validation(format!("serialize maintenance state: {e}")))?;

    let (pre, ops) = match existing {
        None => (
            vec![Precondition::NodeVersion {
                id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                expected: 0,
            }],
            vec![CommitOp::PutNode {
                id: Some(SYSTEM_MAINTENANCE_NODE_ID.to_string()),
                tags: vec![
                    SYSTEM_MAINTENANCE_KIND.to_string(),
                    format!("mode:{}", state.mode.as_str()),
                ],
                owner: OMITTED_ACTOR.to_string(),
                body,
            }],
        ),
        Some(node) => {
            let expected_mode_tag = format!("mode:{}", state.mode.as_str());
            let mut stale_mode_tags: Vec<String> = node
                .tags
                .iter()
                .filter(|t| t.starts_with("mode:") && *t != &expected_mode_tag)
                .cloned()
                .collect();
            let mut ops = Vec::new();
            if !stale_mode_tags.is_empty() {
                stale_mode_tags.sort();
                stale_mode_tags.dedup();
                ops.push(CommitOp::RemoveTags {
                    id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                    tags: stale_mode_tags,
                    actor: caller_principal.to_string(),
                });
            }
            if !node.has_tag(&expected_mode_tag) {
                ops.push(CommitOp::AddTags {
                    id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                    tags: vec![expected_mode_tag],
                    actor: caller_principal.to_string(),
                });
            }
            let patch = maintenance_merge_patch(Some(&node.body), &body);
            ops.push(CommitOp::PatchNode {
                id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                patch,
                actor: caller_principal.to_string(),
            });
            (
                vec![Precondition::NodeVersion {
                    id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                    expected: node.version,
                }],
                ops,
            )
        }
    };

    store.commit_as(&Caller::raw(caller_principal), &pre, &ops)?;
    Ok(())
}

fn maintenance_merge_patch(prev: Option<&Value>, next: &Value) -> Value {
    let mut obj = next.as_object().cloned().unwrap_or_default();
    if let Some(prev_obj) = prev.and_then(Value::as_object) {
        for k in prev_obj.keys() {
            if !obj.contains_key(k) {
                obj.insert(k.clone(), Value::Null);
            }
        }
    }
    Value::Object(obj)
}

/// Active turn handle passed into [`drain_active_turns_for_maintenance`].
pub struct ActiveTurnDrainHandle<T: MaintenanceDrainTurn + ?Sized = dyn MaintenanceDrainTurn> {
    pub session: Arc<T>,
    pub step: Option<u64>,
    pub tool_cancel: CancellationToken,
}

impl<T: MaintenanceDrainTurn + ?Sized> Clone for ActiveTurnDrainHandle<T> {
    fn clone(&self) -> Self {
        Self {
            session: Arc::clone(&self.session),
            step: self.step,
            tool_cancel: self.tool_cancel.clone(),
        }
    }
}

/// Summary of cooperatively draining all in-flight turns while `system:maintenance` is `draining`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainExecutionReport {
    pub parked_turn_ids: Vec<String>,
    pub already_parked_turn_ids: Vec<String>,
    pub already_terminal_turn_ids: Vec<String>,
    pub unsafe_tools_completed: usize,
    pub unsafe_tools_timed_out: usize,
    pub preserved_queued_input_ids: Vec<String>,
}

/// Cooperatively parks every active turn onto `StoreTurnJournal` (`TurnPhase::Parked`,
/// `park_reason = "self_update_drain"`, `clean_shutdown: true`, `crash_restarts` unchanged),
/// allowing active `OneWay`/`Unsafe` tools to finish cleanly up to `unsafe_tool_grace_secs`
/// while retaining all `status:queued` human inputs untouched in `store`.
pub async fn drain_active_turns_for_maintenance<T: MaintenanceDrainTurn + ?Sized + 'static>(
    store: impl Into<Arc<dyn StoreBackend>>,
    active_turns: &[ActiveTurnDrainHandle<T>],
) -> Result<DrainExecutionReport, TurnLeaseError> {
    let store: Arc<dyn StoreBackend> = store.into();
    let st_read = Arc::clone(&store);
    let state = tokio::task::spawn_blocking(move || read_maintenance_state(st_read.as_ref()))
        .await
        .map_err(|e| TurnLeaseError::Backend(format!("maintenance drain store task failed: {e}")))?
        .map_err(TurnLeaseError::Backend)?;
    if !state.is_draining() {
        return Err(TurnLeaseError::Conflict(
            "system:maintenance is not draining".into(),
        ));
    }
    let drain_timeout = state.drain_timeout();
    let unsafe_grace = state.unsafe_tool_grace();

    let mut join_set = tokio::task::JoinSet::new();
    for h in active_turns {
        let sess = Arc::clone(&h.session);
        let step = h.step;
        let cancel = h.tool_cancel.clone();
        join_set.spawn(async move {
            let tid = sess.turn_id().to_string();
            let res = sess.drain_for_maintenance(step, &cancel, unsafe_grace).await;
            (tid, res)
        });
    }

    let outcomes = tokio::time::timeout(drain_timeout, async {
        let mut collected = Vec::with_capacity(active_turns.len());
        while let Some(joined) = join_set.join_next().await {
            if let Ok(item) = joined {
                collected.push(item);
            }
        }
        collected
    })
    .await
    .map_err(|_| {
        join_set.abort_all();
        TurnLeaseError::Backend(format!(
            "maintenance drain exceeded drain_timeout ({}s)",
            drain_timeout.as_secs()
        ))
    })?;

    let mut report = DrainExecutionReport::default();
    for (tid, res) in outcomes {
        match res? {
            MaintenanceDrainOutcome::Parked {
                unsafe_tool_completed,
                unsafe_tool_timed_out,
                ..
            } => {
                report.parked_turn_ids.push(tid);
                if unsafe_tool_completed {
                    report.unsafe_tools_completed += 1;
                }
                if unsafe_tool_timed_out {
                    report.unsafe_tools_timed_out += 1;
                }
            }
            MaintenanceDrainOutcome::AlreadyParked { .. } => {
                report.already_parked_turn_ids.push(tid);
            }
            MaintenanceDrainOutcome::AlreadyTerminal { .. } => {
                report.already_terminal_turn_ids.push(tid);
            }
        }
    }

    let queued_nodes = tokio::task::spawn_blocking(move || {
        store.node_query(NodeQuery {
            tags: vec![
                crate::queued_inputs::NODE_KIND_QUEUED_INPUT.to_string(),
                QueuedInputStatus::Queued.status_tag().to_string(),
            ],
            ..Default::default()
        })
    })
    .await
    .map_err(|e| TurnLeaseError::Backend(format!("maintenance drain store task failed: {e}")))?
    .map_err(TurnLeaseError::Backend)?;
    report.preserved_queued_input_ids = queued_nodes.into_iter().map(|n| n.id).collect();
    report.preserved_queued_input_ids.sort();
    Ok(report)
}

/// Lists all `turn_checkpoint` turn IDs cleanly parked with `park_reason == "self_update_drain"`.
pub fn list_maintenance_parked_turn_ids(store: &dyn StoreBackend) -> Result<Vec<String>, TurnLeaseError> {
    list_maintenance_parked_turn_ids_for_agent(store, None)
}

/// Lists `turn_checkpoint` turn IDs cleanly parked with `park_reason == "self_update_drain"`,
/// optionally scoped to turns owned by `caller_principal` (via `lease:turn:<turn_id>`
/// `holder_principal`, or checkpoint `owner` / `initiating_principal` fallback).
pub fn list_maintenance_parked_turn_ids_for_agent(
    store: &dyn StoreBackend,
    caller_principal: Option<&str>,
) -> Result<Vec<String>, TurnLeaseError> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![
                TURN_CHECKPOINT_KIND.to_string(),
                TurnPhase::Parked.status_tag().to_string(),
            ],
            ..Default::default()
        })
        .map_err(|e| TurnLeaseError::Backend(e.to_string()))?;
    let owner_filter = caller_principal
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut matches: Vec<(i64, String)> = Vec::new();
    for node in nodes {
        let cp: TurnCheckpointState = serde_json::from_value(node.body.clone()).map_err(|e| {
            TurnLeaseError::Backend(format!("invalid turn_checkpoint '{}': {e}", node.id))
        })?;
        if !cp.is_maintenance_parked() {
            continue;
        }
        if let Some(target) = owner_filter {
            if !turn_belongs_to_principal(store, &node, &cp, target)? {
                continue;
            }
        }
        matches.push((cp.updated_at_ms, cp.turn_id));
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(matches.into_iter().map(|(_, tid)| tid).collect())
}

fn turn_belongs_to_principal(
    store: &dyn StoreBackend,
    cp_node: &Node,
    cp: &TurnCheckpointState,
    caller_principal: &str,
) -> Result<bool, TurnLeaseError> {
    if let Ok(lease_id) = turn_lease_node_id(&cp.turn_id) {
        if let Some(lease_node) = store
            .node_get(&lease_id)
            .map_err(|e| TurnLeaseError::Backend(e.to_string()))?
            .filter(|n| !n.deleted)
        {
            if let Some(holder) = lease_node
                .body
                .get("holder_principal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(holder == caller_principal);
            }
        }
    }
    if cp_node.owner != OMITTED_ACTOR && !cp_node.owner.trim().is_empty() {
        return Ok(cp_node.owner == caller_principal);
    }
    Ok(cp.initiating_principal.as_deref() == Some(caller_principal))
}

/// Resumed turn metadata emitted by [`rehydrate_after_maintenance`].
#[derive(Debug, Clone)]
pub struct RehydratedTurn {
    pub turn_id: String,
    pub lease: TurnLeaseHandle,
    pub checkpoint: TurnCheckpointState,
    pub replay_tools: Vec<ToolCall>,
    pub synthesized_results: Vec<ToolResult>,
}

/// Full startup rehydration result after `system:maintenance` clears (`mode == "live"`).
#[derive(Debug, Clone, Default)]
pub struct MaintenanceRehydrationReport {
    pub resumed_turns: Vec<RehydratedTurn>,
    pub stalled_turns: Vec<(String, TurnCheckpointState)>,
    pub contended_turn_ids: Vec<String>,
    pub queued_inputs: Vec<QueuedInputRecord>,
    pub queued_command_ids: Vec<String>,
}

/// Startup rehydration scan (`§6.3` Step 5):
/// 1. Refuses fail-closed if `system:maintenance` is still `draining`.
/// 2. Scans `turn_checkpoint` nodes (`status:parked`, `park_reason = "self_update_drain"`,
///    `clean_shutdown: true`) belonging to `caller_principal`, acquires `lease:turn:<turn_id>`
///    (skipping `TurnLeaseError::Contended` turns claimed concurrently), transitions
///    `TurnPhase::Resuming` (preserving `crash_restarts == 0` and exact `step` +
///    `provider_cache_uuid`), drains buffered `turn_signal`s, and enforces
///    `op_dedupe` / `E_EXECUTION_UNKNOWN` on open intents.
/// 3. Queries all preserved `status:queued` `queued_input`s targeted to `caller_principal` in
///    ascending causal order plus queued `agent_command` IDs in ascending `seq` order.
pub async fn rehydrate_after_maintenance(
    store: impl Into<Arc<dyn StoreBackend>>,
    caller_principal: &str,
    boot_id: &str,
    registry: &BTreeMap<String, (DoorClass, ToolReplaySafety)>,
    poll: RecoveryPollConfig,
) -> Result<MaintenanceRehydrationReport, TurnLeaseError> {
    let store: Arc<dyn StoreBackend> = store.into();
    let caller_owned = caller_principal.to_string();
    let st_pre = Arc::clone(&store);
    let parked_ids = tokio::task::spawn_blocking(move || {
        if is_maintenance_draining(st_pre.as_ref()) {
            return Err(TurnLeaseError::Conflict(
                "system:maintenance is still draining; cannot rehydrate yet".into(),
            ));
        }
        list_maintenance_parked_turn_ids_for_agent(st_pre.as_ref(), Some(&caller_owned))
    })
    .await
    .map_err(|e| TurnLeaseError::Backend(format!("maintenance rehydrate store task failed: {e}")))??;
    let journal = StoreTurnJournal::new(Arc::clone(&store), caller_principal, boot_id);
    let mut report = MaintenanceRehydrationReport::default();

    for turn_id in parked_ids {
        match reconstruct_and_resume(&journal, &turn_id, registry, poll).await {
            Ok(RecoveryDecision::Resume {
                lease,
                checkpoint,
                replay_tools,
                synthesized_results,
            }) => {
                report.resumed_turns.push(RehydratedTurn {
                    turn_id,
                    lease,
                    checkpoint,
                    replay_tools,
                    synthesized_results,
                });
            }
            Ok(RecoveryDecision::Stalled { checkpoint, .. }) => {
                report.stalled_turns.push((turn_id, checkpoint));
            }
            Ok(
                RecoveryDecision::AlreadyTerminal { .. }
                | RecoveryDecision::Fresh { .. }
                | RecoveryDecision::StillParked { .. }
                | RecoveryDecision::ResumedFromPark { .. },
            ) => {}
            Err(TurnLeaseError::Contended(_)) => {
                report.contended_turn_ids.push(turn_id);
            }
            Err(err) => return Err(err),
        }
    }

    let caller_post = caller_principal.to_string();
    let (queued_inputs, cmd_ids) = tokio::task::spawn_blocking(move || {
        let queued = list_all_queued_inputs_for_agent(
            store.as_ref(),
            &caller_post,
            QueuedInputStatus::Queued,
        )
        .map_err(|e| TurnLeaseError::Backend(e.to_string()))?;

        let cmd_nodes = store
            .node_query(NodeQuery {
                tags: vec![
                    AGENT_COMMAND_KIND.to_string(),
                    AgentCommandStatus::Queued.status_tag().to_string(),
                ],
                limit: Some(MAX_COMMAND_SCAN_LIMIT),
                ..Default::default()
            })
            .map_err(TurnLeaseError::Backend)?;
        let mut cmd_ids: Vec<String> = cmd_nodes.into_iter().map(|n| n.id).collect();
        if cmd_ids.len() > 1 {
            let mut seq_by_id = BTreeMap::new();
            if let Ok(events) = store.events_query(EventQuery {
                any_of: vec![EventFilter {
                    kinds: vec!["node.put".to_string()],
                    targets: cmd_ids.clone(),
                    ..Default::default()
                }],
                ..Default::default()
            }) {
                for ev in events {
                    seq_by_id.entry(ev.target).or_insert(ev.seq);
                }
            }
            cmd_ids.sort_by(|a, b| {
                seq_by_id
                    .get(a)
                    .copied()
                    .unwrap_or(u64::MAX)
                    .cmp(&seq_by_id.get(b).copied().unwrap_or(u64::MAX))
                    .then_with(|| a.cmp(b))
            });
        }
        Ok::<_, TurnLeaseError>((queued, cmd_ids))
    })
    .await
    .map_err(|e| TurnLeaseError::Backend(format!("maintenance rehydrate store task failed: {e}")))??;
    report.queued_inputs = queued_inputs;
    report.queued_command_ids = cmd_ids;
    Ok(report)
}

/// Convenience helper for `read_maintenance_state` callers checking mode without `TurnLeaseError`.
pub fn maintenance_mode(store: &dyn StoreBackend) -> Result<MaintenanceMode, String> {
    read_maintenance_state(store).map(|s| s.mode)
}
