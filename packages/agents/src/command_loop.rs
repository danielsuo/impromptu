//! Re-exports canonical `agent_command` / `state/events` contracts from [`impromptu_core::state`]
//! and hosts the [`StoreBackend`]-backed [`StoreTurnJournal`] ([`impromptu_core::agent::TurnJournal`]) adapter.

pub use impromptu_core::state::events::*;

use impromptu_core::agent::{
    clamp_max_crash_restarts, turn_checkpoint_node_id, turn_lease_node_id, turn_signal_node_id,
    validate_turn_id, AcquireTurnOutcome, OpDedupeProbe, ParkReleaseOutcome, TurnCheckpointState,
    TurnJournal, TurnLeaseError, TurnLeaseHandle, TurnPhase, TurnSignalKind, TurnSignalRecord,
    TurnSignalStatus, DEFAULT_TURN_LEASE_TTL_MS, MAX_TURN_LEASE_TTL_MS, MIN_TURN_LEASE_TTL_MS,
    PARK_REASON_SELF_UPDATE_DRAIN, TURN_CHECKPOINT_KIND, TURN_CHECKPOINT_STATUS_TAGS,
    TURN_SIGNAL_ID_PREFIX, TURN_SIGNAL_KIND, TURN_SIGNAL_STATUS_TAGS,
};
use impromptu_core::state::{
    register_known_node_kinds, ActorHandleKind, Caller, CommitError, CommitOp,
    CommitResult, EdgeKind, EdgeSchema, FieldType, GraphSchemaRegistry, GraphSchemaSink, Node,
    NodeKind, NodeQuery, NodeSchema, OpStatusKind, Precondition, StoreBackend, StoreBackendExt,
    LEASE_NODE_TAG, OMITTED_ACTOR,
};
use impromptu_core::RefFut;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn register_agent_command_graph_schema_into(
    sink: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    register_known_node_kinds([AGENT_COMMAND_KIND]);
    if sink.node_schema(AGENT_COMMAND_KIND).is_none() {
        let schema = NodeSchema::new(NodeKind::new(AGENT_COMMAND_KIND)?)
            .with_required_fields(["op", "door"])
            .with_field_type("op", FieldType::NonEmptyString)
            .with_field_type("door", FieldType::NonEmptyString)
            .with_allowed_status_tags(AgentCommandStatus::ALL_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true);
        sink.register_node(schema)?;
    }
    if sink.edge_schema(EDGE_COMMAND_ASSIGNED_TO).is_none() {
        sink.register_edge(
            EdgeSchema::any(EdgeKind::new(EDGE_COMMAND_ASSIGNED_TO)?).with_to_actors([
                ActorHandleKind::Human,
                ActorHandleKind::Agent,
                ActorHandleKind::Role,
            ]),
        )?;
    }
    Ok(())
}

/// Registers the neutral `agent_command` node schema and canonical `assigned_to` edge schema on
/// `reg` (preserving any existing schemas).
pub fn register_agent_command_graph_schema(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_agent_command_graph_schema_into(reg)
}

/// Registers the durable turn node schemas (`turn_checkpoint` and `turn_signal`) on `reg`
/// without requiring L2 imports (`packages/turn` stays `impromptu_store`-free).
pub fn register_durable_turn_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    if reg.node_schema(TURN_CHECKPOINT_KIND).is_none() {
        let mut s = NodeSchema::new(NodeKind::new(TURN_CHECKPOINT_KIND)?)
            .with_required_fields(["turn_id", "phase", "step", "last_fencing_token", "crash_restarts", "max_crash_restarts"])
            .with_allowed_status_tags(TURN_CHECKPOINT_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true);
        for f in ["turn_id", "phase"] { s = s.with_field_type(f, FieldType::NonEmptyString); }
        for f in ["step", "last_fencing_token", "crash_restarts", "max_crash_restarts"] { s = s.with_field_type(f, FieldType::Integer); }
        reg.register_node(s)?;
    }
    if reg.node_schema(TURN_SIGNAL_KIND).is_none() {
        let mut s = NodeSchema::new(NodeKind::new(TURN_SIGNAL_KIND)?)
            .with_required_fields(["turn_id", "signal_key", "signal_kind", "created_at_ms"])
            .with_field_type("created_at_ms", FieldType::Integer)
            .with_allowed_status_tags(TURN_SIGNAL_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true);
        for f in ["turn_id", "signal_key", "signal_kind"] { s = s.with_field_type(f, FieldType::NonEmptyString); }
        reg.register_node(s)?;
    }
    Ok(())
}

async fn run_journal_blocking<T, F>(f: F) -> Result<T, TurnLeaseError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, TurnLeaseError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| TurnLeaseError::Backend(format!("turn journal store task failed: {e}")))?
}

/// Store-backed [`TurnJournal`] fenced by `lease:turn:<turn_id>` (`specs/multiplayer-and-durable-turns.md` §3).
#[derive(Clone)]
pub struct StoreTurnJournal {
    store: Arc<dyn StoreBackend>,
    caller_principal: String,
    boot_id: String,
    ttl_ms: i64,
}

impl StoreTurnJournal {
    pub fn new(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller_principal: impl Into<String>,
        boot_id: impl Into<String>,
    ) -> Self {
        Self { store: store.into(), caller_principal: caller_principal.into(), boot_id: boot_id.into(), ttl_ms: DEFAULT_TURN_LEASE_TTL_MS }
    }

    pub fn with_ttl_ms(mut self, ttl_ms: i64) -> Self {
        self.ttl_ms = ttl_ms.clamp(MIN_TURN_LEASE_TTL_MS, MAX_TURN_LEASE_TTL_MS);
        self
    }

    fn map_commit_err(err: CommitError) -> TurnLeaseError {
        match err {
            CommitError::PreconditionFailed(m) => TurnLeaseError::Conflict(m),
            CommitError::PermissionDenied(m) => TurnLeaseError::LeaseLost(m),
            other => TurnLeaseError::Backend(other.to_string()),
        }
    }

    fn live_node(&self, id: &str) -> Result<Option<Node>, TurnLeaseError> {
        self.store.node_get(id).map(|o| o.filter(|n| !n.deleted)).map_err(TurnLeaseError::Backend)
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, TurnLeaseError> {
        self.store
            .commit_as(&Caller::raw(&self.caller_principal), pre, ops)
            .map_err(Self::map_commit_err)
    }

    fn check_signal_sync(&self, turn_id: &str, wake_on: &[String]) -> Result<Vec<TurnSignalRecord>, TurnLeaseError> {
        let tid = validate_turn_id(turn_id).map_err(TurnLeaseError::Conflict)?;
        let (now_ms, prefix) = (self.store.now_ms(), format!("{TURN_SIGNAL_ID_PREFIX}{tid}:"));
        let nodes = self.store.node_query(NodeQuery { tags: vec![TURN_SIGNAL_KIND.into(), "status:pending".into()], ..Default::default() }).map_err(TurnLeaseError::Backend)?;
        let mut out = Vec::new();
        for node in nodes.into_iter().filter(|n| n.id.starts_with(&prefix)) {
            let rec = Self::signal_from_node(&node)?;
            if rec.expires_at_ms.is_none_or(|exp| now_ms < exp) && (wake_on.is_empty() || wake_on.iter().any(|w| *w == rec.signal_key || w == rec.signal_kind.as_str())) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    fn checkpoint_upsert_ops(&self, cp_id: &str, existing: Option<&Node>, next: &TurnCheckpointState) -> Result<(Vec<Precondition>, Vec<CommitOp>), TurnLeaseError> {
        let next_tag = next.phase.status_tag().to_string();
        let Some(prev_node) = existing else {
            let body = serde_json::to_value(next).map_err(|e| TurnLeaseError::Backend(e.to_string()))?;
            return Ok((
                vec![Precondition::NodeVersion { id: cp_id.to_string(), expected: 0 }],
                vec![CommitOp::PutNode { id: Some(cp_id.to_string()), tags: vec![TURN_CHECKPOINT_KIND.into(), next_tag], owner: OMITTED_ACTOR.into(), body }],
            ));
        };
        let prev_cp = Self::parse_checkpoint_node(prev_node)?;
        if next.last_fencing_token < prev_cp.last_fencing_token {
            return Err(TurnLeaseError::Conflict(format!("fencing regression ({} < {}) on '{cp_id}'", next.last_fencing_token, prev_cp.last_fencing_token)));
        }
        let patch = next.merge_patch(Some(&prev_node.body)).map_err(TurnLeaseError::Backend)?;
        let stale: Vec<String> = prev_node.tags.iter().filter(|t| t.starts_with("status:") && *t != &next_tag).cloned().collect();
        let mut ops = Vec::new();
        if !stale.is_empty() {
            ops.push(CommitOp::RemoveTags { id: cp_id.into(), tags: stale, actor: OMITTED_ACTOR.into() });
        }
        if !prev_node.has_tag(&next_tag) {
            ops.push(CommitOp::AddTags { id: cp_id.into(), tags: vec![next_tag], actor: OMITTED_ACTOR.into() });
        }
        ops.push(CommitOp::PatchNode { id: cp_id.into(), patch, actor: OMITTED_ACTOR.into() });
        Ok((vec![Precondition::NodeVersion { id: cp_id.into(), expected: prev_node.version }], ops))
    }

    fn verify_held_lease(&self, lease: &TurnLeaseHandle) -> Result<(Node, CommandLeaseInfo, i64), TurnLeaseError> {
        let node = self.live_node(&lease.lease_id)?.ok_or_else(|| TurnLeaseError::LeaseLost("lease node missing".into()))?;
        if node.has_tag("status:completed") {
            return Err(TurnLeaseError::LeaseLost("lease already completed".into()));
        }
        let rec: CommandLeaseInfo = serde_json::from_value(node.body.clone()).map_err(|e| TurnLeaseError::Backend(format!("invalid lease: {e}")))?;
        let now_ms = self.store.now_ms();
        if rec.holder_principal != self.caller_principal || rec.holder_boot_id != self.boot_id || rec.fencing_token != lease.fencing_token || now_ms >= rec.expires_at_ms {
            return Err(TurnLeaseError::LeaseLost(format!("lease '{}' fenced or expired", lease.lease_id)));
        }
        Ok((node, rec, now_ms))
    }

    fn commit_cp_with_lease(
        &self,
        lease: &TurnLeaseHandle,
        next: &TurnCheckpointState,
        extra_pre: Vec<Precondition>,
        extra_ops: Vec<CommitOp>,
    ) -> Result<(CommitResult, TurnCheckpointState), TurnLeaseError> {
        let (lease_node, _, now_ms) = self.verify_held_lease(lease)?;
        let cp_id = turn_checkpoint_node_id(&lease.turn_id).map_err(TurnLeaseError::Conflict)?;
        let existing_cp = self.live_node(&cp_id)?;
        let mut next_cp = next.clone();
        next_cp.last_fencing_token = next_cp.last_fencing_token.max(lease.fencing_token);
        next_cp.updated_at_ms = now_ms;
        let (mut pre, mut ops) = self.checkpoint_upsert_ops(&cp_id, existing_cp.as_ref(), &next_cp)?;
        pre.push(Precondition::NodeVersion { id: lease.lease_id.clone(), expected: lease_node.version });
        pre.extend(extra_pre);
        ops.extend(extra_ops);
        let res = self.commit(&pre, &ops)?;
        Ok((res, next_cp))
    }

    fn signal_from_node(node: &Node) -> Result<TurnSignalRecord, TurnLeaseError> {
        let status = TurnSignalStatus::from_tags(&node.tags).map_err(TurnLeaseError::Backend)?;
        let mut rec: TurnSignalRecord = serde_json::from_value(node.body.clone()).map_err(|e| TurnLeaseError::Backend(format!("invalid turn_signal '{}': {e}", node.id)))?;
        (rec.id, rec.status) = (node.id.clone(), status);
        Ok(rec)
    }

    fn parse_checkpoint_node(node: &Node) -> Result<TurnCheckpointState, TurnLeaseError> {
        serde_json::from_value(node.body.clone()).map_err(|e| TurnLeaseError::Backend(format!("invalid turn_checkpoint '{}': {e}", node.id)))
    }
}

impl TurnJournal for StoreTurnJournal {
    fn acquire_or_steal_lease<'a>(&'a self, turn_id: &'a str, ttl_ms: Option<i64>) -> RefFut<'a, Result<AcquireTurnOutcome, TurnLeaseError>> {
        let this = self.clone();
        let turn_id = turn_id.to_string();
        Box::pin(async move {
            run_journal_blocking(move || {
                let tid = validate_turn_id(&turn_id).map_err(TurnLeaseError::Conflict)?;
                let (lease_id, cp_id) = (turn_lease_node_id(&tid).map_err(TurnLeaseError::Conflict)?, turn_checkpoint_node_id(&tid).map_err(TurnLeaseError::Conflict)?);
                let ttl = ttl_ms.unwrap_or(this.ttl_ms).clamp(MIN_TURN_LEASE_TTL_MS, MAX_TURN_LEASE_TTL_MS);
                let now_ms = this.store.now_ms();
                let expires_at_ms = now_ms.saturating_add(ttl);
                let existing_lease = this.live_node(&lease_id)?;
                let (lease_pre, lease_op, fence, had_prev_lease) = match existing_lease {
                    None => {
                        let body = json!({ "holder_principal": this.caller_principal, "holder_boot_id": this.boot_id, "fencing_token": 1, "acquired_at_ms": now_ms, "expires_at_ms": expires_at_ms, "ttl_ms": ttl });
                        (Precondition::NodeVersion { id: lease_id.clone(), expected: 0 }, CommitOp::PutNode { id: Some(lease_id.clone()), tags: vec![LEASE_NODE_TAG.into()], owner: OMITTED_ACTOR.into(), body }, 1u64, false)
                    }
                    Some(node) => {
                        if node.has_tag("status:completed") {
                            return Err(TurnLeaseError::Contended("turn lease is already completed".into()));
                        }
                        let prev: CommandLeaseInfo = serde_json::from_value(node.body.clone()).map_err(|e| TurnLeaseError::Backend(format!("invalid lease '{lease_id}': {e}")))?;
                        let same_holder = prev.holder_principal == this.caller_principal && !prev.holder_boot_id.is_empty() && prev.holder_boot_id == this.boot_id;
                        if !same_holder && now_ms < prev.expires_at_ms {
                            return Err(TurnLeaseError::Contended(format!("turn lease '{lease_id}' is currently held")));
                        }
                        let next_fence = prev.fencing_token.checked_add(1).ok_or_else(|| TurnLeaseError::Backend("fencing_token overflow".into()))?;
                        let patch = json!({ "holder_principal": this.caller_principal, "holder_boot_id": this.boot_id, "fencing_token": next_fence, "acquired_at_ms": now_ms, "expires_at_ms": expires_at_ms, "ttl_ms": ttl, "completed_at_ms": null });
                        (Precondition::NodeVersion { id: lease_id.clone(), expected: node.version }, CommitOp::PatchNode { id: lease_id.clone(), patch, actor: OMITTED_ACTOR.into() }, next_fence, true)
                    }
                };
                let existing_cp = this.live_node(&cp_id)?;
                let (mut pre, mut ops) = (vec![lease_pre], vec![lease_op]);
                let (mut crashed_stalled, mut recovered_cp) = (None, None);
                if let Some(ref cp_node) = existing_cp {
                    let mut cp = Self::parse_checkpoint_node(cp_node)?;
                    if !cp.clean_shutdown && !cp.phase.is_terminal() {
                        cp.crash_restarts = cp.crash_restarts.saturating_add(1);
                    }
                    (cp.last_fencing_token, cp.updated_at_ms) = (cp.last_fencing_token.max(fence), now_ms);
                    let max = clamp_max_crash_restarts(cp.max_crash_restarts);
                    if cp.crash_restarts > max {
                        (cp.phase, cp.clean_shutdown) = (TurnPhase::Failed, true);
                        cp.error = Some(format!("turn '{tid}' exceeded max_crash_restarts ({max}) with {} crashes", cp.crash_restarts));
                        let inbox_id = format!("inbox:turn_stalled:{tid}");
                        crashed_stalled = Some((cp.clone(), inbox_id.clone()));
                        if had_prev_lease {
                            ops[0] = CommitOp::PatchNode { id: lease_id.clone(), patch: json!({ "holder_principal": this.caller_principal, "holder_boot_id": "", "fencing_token": fence, "acquired_at_ms": now_ms, "expires_at_ms": 0, "ttl_ms": ttl, "completed_at_ms": now_ms }), actor: OMITTED_ACTOR.into() };
                            ops.push(CommitOp::AddTags { id: lease_id.clone(), tags: vec!["status:completed".into()], actor: OMITTED_ACTOR.into() });
                        }
                        pre.push(Precondition::NodeVersion { id: inbox_id.clone(), expected: 0 });
                        ops.push(CommitOp::PutNode { id: Some(inbox_id), tags: vec!["inbox".into(), "status:pending".into(), "attention:stalled".into()], owner: OMITTED_ACTOR.into(), body: cp.stalled_inbox_body(max) });
                    } else {
                        recovered_cp = Some(cp.clone());
                    }
                    let (cp_pre, cp_ops) = this.checkpoint_upsert_ops(&cp_id, Some(cp_node), &cp)?;
                    pre.extend(cp_pre);
                    ops.extend(cp_ops);
                }
                this.commit(&pre, &ops).map_err(|e| match e { TurnLeaseError::Conflict(m) => TurnLeaseError::Contended(m), other => other })?;
                if let Some((checkpoint, inbox_id)) = crashed_stalled {
                    return Ok(AcquireTurnOutcome::Stalled { checkpoint, inbox_node_id: Some(inbox_id) });
                }
                let lease = TurnLeaseHandle { turn_id: tid, lease_id, fencing_token: fence, ttl_ms: ttl, expires_at_ms };
                Ok(match recovered_cp {
                    Some(checkpoint) => AcquireTurnOutcome::Recovered { lease, checkpoint },
                    None => AcquireTurnOutcome::Fresh { lease },
                })
            }).await
        })
    }

    fn renew_lease<'a>(&'a self, lease: &'a TurnLeaseHandle) -> RefFut<'a, Result<TurnLeaseHandle, TurnLeaseError>> {
        let this = self.clone();
        let lease = lease.clone();
        Box::pin(async move {
            run_journal_blocking(move || {
                let (node, mut rec, now_ms) = this.verify_held_lease(&lease)?;
                rec.expires_at_ms = now_ms.saturating_add(rec.ttl_ms);
                let patch = serde_json::to_value(&rec).map_err(|e| TurnLeaseError::Backend(e.to_string()))?;
                this.commit(&[Precondition::NodeVersion { id: lease.lease_id.clone(), expected: node.version }], &[CommitOp::PatchNode { id: lease.lease_id.clone(), patch, actor: OMITTED_ACTOR.into() }])?;
                Ok(TurnLeaseHandle { expires_at_ms: rec.expires_at_ms, ..lease })
            }).await
        })
    }

    fn commit_phase<'a>(&'a self, lease: &'a TurnLeaseHandle, next: &'a TurnCheckpointState) -> RefFut<'a, Result<TurnCheckpointState, TurnLeaseError>> {
        let this = self.clone();
        let lease = lease.clone();
        let next = next.clone();
        Box::pin(async move {
            run_journal_blocking(move || {
                let cp_id = turn_checkpoint_node_id(&next.turn_id).map_err(TurnLeaseError::Conflict)?;
                let (res, next_cp) = this.commit_cp_with_lease(&lease, &next, Vec::new(), Vec::new())?;
                if let Some(n) = res.nodes.into_iter().rfind(|n| n.id == cp_id) {
                    return Self::parse_checkpoint_node(&n);
                }
                Ok(next_cp)
            }).await
        })
    }

    fn emit_signal<'a>(&'a self, turn_id: &'a str, signal_key: &'a str, kind: TurnSignalKind, payload: Value, source_event_seq: Option<u64>, expires_at_ms: Option<i64>) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>> {
        let this = self.clone();
        let turn_id = turn_id.to_string();
        let signal_key = signal_key.to_string();
        Box::pin(async move {
            run_journal_blocking(move || {
                let tid = validate_turn_id(&turn_id).map_err(TurnLeaseError::Conflict)?;
                let sig_id = turn_signal_node_id(&tid, &signal_key).map_err(TurnLeaseError::Conflict)?;
                let rec = TurnSignalRecord { id: sig_id.clone(), turn_id: tid, signal_key: signal_key.trim().into(), signal_kind: kind, payload, source_event_seq, created_at_ms: this.store.now_ms(), expires_at_ms, status: TurnSignalStatus::Pending };
                let body = serde_json::to_value(&rec).map_err(|e| TurnLeaseError::Backend(e.to_string()))?;
                match this.commit(&[Precondition::NodeVersion { id: sig_id.clone(), expected: 0 }], &[CommitOp::PutNode { id: Some(sig_id.clone()), tags: vec![TURN_SIGNAL_KIND.into(), "status:pending".into()], owner: OMITTED_ACTOR.into(), body }]) {
                    Ok(_) => Ok(rec),
                    Err(TurnLeaseError::Conflict(_)) => Self::signal_from_node(&this.live_node(&sig_id)?.ok_or_else(|| TurnLeaseError::Conflict("signal missing".into()))?),
                    Err(other) => Err(other),
                }
            }).await
        })
    }

    fn check_signal<'a>(&'a self, turn_id: &'a str, wake_on: &'a [String]) -> RefFut<'a, Result<Vec<TurnSignalRecord>, TurnLeaseError>> {
        let this = self.clone();
        let turn_id = turn_id.to_string();
        let wake_on = wake_on.to_vec();
        Box::pin(async move {
            run_journal_blocking(move || this.check_signal_sync(&turn_id, &wake_on)).await
        })
    }

    fn consume_signal<'a>(&'a self, lease: &'a TurnLeaseHandle, signal_id: &'a str) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>> {
        let this = self.clone();
        let lease = lease.clone();
        let signal_id = signal_id.to_string();
        Box::pin(async move {
            run_journal_blocking(move || {
                let (lease_node, _, _) = this.verify_held_lease(&lease)?;
                let expected_prefix = format!("{TURN_SIGNAL_ID_PREFIX}{}:", lease.turn_id);
                if !signal_id.starts_with(&expected_prefix) {
                    return Err(TurnLeaseError::Conflict(format!("signal '{signal_id}' does not belong to turn '{}'", lease.turn_id)));
                }
                let sig_node = this.live_node(&signal_id)?.ok_or_else(|| TurnLeaseError::Conflict(format!("signal '{signal_id}' missing")))?;
                if !sig_node.has_tag("status:pending") {
                    return Err(TurnLeaseError::Conflict(format!("signal '{signal_id}' is not status:pending")));
                }
                let res = this.commit(
                    &[Precondition::NodeVersion { id: lease.lease_id.clone(), expected: lease_node.version }, Precondition::NodeVersion { id: signal_id.clone(), expected: sig_node.version }],
                    &[CommitOp::RemoveTags { id: signal_id.clone(), tags: vec!["status:pending".into()], actor: OMITTED_ACTOR.into() }, CommitOp::AddTags { id: signal_id.clone(), tags: vec!["status:consumed".into()], actor: OMITTED_ACTOR.into() }],
                )?;
                if let Some(updated) = res.nodes.into_iter().rfind(|n| n.id == signal_id) {
                    return Self::signal_from_node(&updated);
                }
                let mut rec = Self::signal_from_node(&sig_node)?;
                rec.status = TurnSignalStatus::Consumed;
                Ok(rec)
            }).await
        })
    }

    fn release_park<'a>(&'a self, lease: &'a TurnLeaseHandle, checkpoint: &'a TurnCheckpointState, awaited_signal_keys: &'a [String]) -> RefFut<'a, Result<ParkReleaseOutcome, TurnLeaseError>> {
        let this = self.clone();
        let lease = lease.clone();
        let checkpoint = checkpoint.clone();
        let awaited = awaited_signal_keys.to_vec();
        Box::pin(async move {
            run_journal_blocking(move || {
                let is_maintenance_drain = checkpoint.park_reason.as_deref() == Some(PARK_REASON_SELF_UPDATE_DRAIN);
                if !is_maintenance_drain {
                    let existing_sigs = this.check_signal_sync(&lease.turn_id, &awaited)?;
                    if !existing_sigs.is_empty() {
                        return Ok(ParkReleaseOutcome::SignalArrived(existing_sigs));
                    }
                }
                let mut next_cp = checkpoint;
                (next_cp.phase, next_cp.clean_shutdown) = (TurnPhase::Parked, true);
                let sig_pre = if is_maintenance_drain {
                    Vec::new()
                } else {
                    awaited
                        .iter()
                        .map(|k| turn_signal_node_id(&lease.turn_id, k).map(|id| Precondition::NodeVersion { id, expected: 0 }).map_err(TurnLeaseError::Conflict))
                        .collect::<Result<Vec<_>, _>>()?
                };
                let rel_op = vec![CommitOp::PatchNode { id: lease.lease_id.clone(), patch: json!({ "expires_at_ms": 0, "holder_boot_id": "" }), actor: OMITTED_ACTOR.into() }];
                match this.commit_cp_with_lease(&lease, &next_cp, sig_pre, rel_op) {
                    Ok(_) => Ok(ParkReleaseOutcome::ParkedReleased),
                    Err(TurnLeaseError::Conflict(msg)) if !is_maintenance_drain => {
                        let arrived = this.check_signal_sync(&lease.turn_id, &awaited)?;
                        if arrived.is_empty() { Err(TurnLeaseError::Conflict(msg)) } else { Ok(ParkReleaseOutcome::SignalArrived(arrived)) }
                    }
                    Err(other) => Err(other),
                }
            }).await
        })
    }

    fn release_terminal<'a>(&'a self, lease: &'a TurnLeaseHandle, checkpoint: &'a TurnCheckpointState) -> RefFut<'a, Result<(), TurnLeaseError>> {
        let this = self.clone();
        let lease = lease.clone();
        let mut next_cp = checkpoint.clone();
        Box::pin(async move {
            run_journal_blocking(move || {
                let now_ms = this.store.now_ms();
                next_cp.clean_shutdown = true;
                let ops = vec![
                    CommitOp::PatchNode { id: lease.lease_id.clone(), patch: json!({ "expires_at_ms": 0, "holder_boot_id": "", "completed_at_ms": now_ms }), actor: OMITTED_ACTOR.into() },
                    CommitOp::AddTags { id: lease.lease_id.clone(), tags: vec!["status:completed".into()], actor: OMITTED_ACTOR.into() },
                ];
                this.commit_cp_with_lease(&lease, &next_cp, Vec::new(), ops)?;
                Ok(())
            }).await
        })
    }

    fn probe_op<'a>(&'a self, client_op_id: &'a str) -> RefFut<'a, Result<OpDedupeProbe, TurnLeaseError>> {
        let this = self.clone();
        let client_op_id = client_op_id.to_string();
        Box::pin(async move {
            run_journal_blocking(move || {
                let rec = this
                    .store
                    .op_status(&this.caller_principal, &client_op_id, &this.boot_id)
                    .map_err(TurnLeaseError::Backend)?;
                Ok(match rec {
                    None => OpDedupeProbe::Absent,
                    Some(r) => match r.status {
                        OpStatusKind::Pending => OpDedupeProbe::Pending,
                        OpStatusKind::Committed => OpDedupeProbe::Committed { outcome: r.outcome.unwrap_or(Value::Null) },
                        OpStatusKind::Rejected => OpDedupeProbe::Rejected { error: r.error.unwrap_or_else(|| "op rejected".into()), outcome: r.outcome },
                        OpStatusKind::Unknown => OpDedupeProbe::Unknown,
                    },
                })
            }).await
        })
    }

    fn load_checkpoint<'a>(&'a self, turn_id: &'a str) -> RefFut<'a, Result<Option<TurnCheckpointState>, TurnLeaseError>> {
        let this = self.clone();
        let turn_id = turn_id.to_string();
        Box::pin(async move {
            run_journal_blocking(move || {
                let cp_id = turn_checkpoint_node_id(&turn_id).map_err(TurnLeaseError::Conflict)?;
                this.live_node(&cp_id)?.map(|n| Self::parse_checkpoint_node(&n)).transpose()
            }).await
        })
    }
}

